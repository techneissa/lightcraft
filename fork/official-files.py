#!/usr/bin/env python3
"""Keep the fork's additions out of official's files, so that official updates do not clash on them.

    python3 -I fork/official-files.py --check    fail when one of the rules below is broken (Fork CI runs this)
    python3 -I fork/official-files.py --shrink   drop the lines of fork/official-files.txt that no longer apply

1. Official's language files (crates/ui-egui/locales/*.json), docs/whats-new.md and docs/parity-checklist.md are
   exactly what the official commit merged last has. The fork's own text goes in crates/ui-egui/locales/fork/,
   fork/whats-new.md and fork/parity-checklist.md.
2. In official's Rust files, a `mod` line of the fork is `mod fork;` and stands for all its modules there; an entry of
   the fork in a shared list (LISTS below) goes in the fork's own list. fork/official-files.txt names the cases that
   were there before this rule. It only shrinks: a case that is gone has to leave the file.

It compares with official's version of each file and builds nothing. When the clone does not know official's `main` (a
CI checkout), it fetches what it needs from GitHub.
"""

import json
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIST = ROOT / "fork/official-files.txt"
OFFICIAL = "https://github.com/storytold/lightcraft.git"

LOCALES = "crates/ui-egui/locales"
NOTES = {"docs/whats-new.md": "fork/whats-new.md", "docs/parity-checklist.md": "fork/parity-checklist.md"}

MOD = re.compile(r"^\s*(?:pub(?:\([^)]*\))? )?mod (\w+);", re.M)
# The shared lists: what an entry looks like in each file. Its name is the group.
LISTS = {
    "crates/engine/src/cmd.rs": re.compile(r"\.extend\((\w+)::specs\(\)\)"),
    "crates/ui-egui/src/menus/ui_commands.rs": re.compile(r'^\s*\("(\w+\.[\w.]+)",', re.M),
    "crates/ui-egui/src/menus/menubar.rs": re.compile(r'"([a-z]\w*\.[\w.]+)"'),
    "crates/ui-egui/src/shortcuts.rs": re.compile(r'^\s*\(?"([a-z]\w*\.[\w.]+)",', re.M),
    "crates/ui-egui/src/app/frame.rs": re.compile(r"^\s*((?:crate|panels)::[\w:]+)\((?:self|app)\b", re.M),
}


def git(*args, cwd=ROOT, check=True):
    out = subprocess.run(["git", *args], cwd=cwd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if check and out.returncode != 0:
        sys.exit(f"official-files: git {' '.join(args[:3])}: {out.stderr.strip()}")
    return out.stdout.strip() if out.returncode == 0 else ""


def official_commit():
    """The official commit merged last: where this branch and official's `main` meet."""
    for line in git("config", "--get-regexp", r"^remote\..*\.url$", check=False).splitlines():
        key, url = line.split(None, 1)
        ref = f"refs/remotes/{key[len('remote.'):-len('.url')]}/main"
        if re.search(r"[:/]storytold/lightcraft(\.git)?/?$", url) and git("rev-parse", "-q", "--verify", ref, check=False):
            return git("merge-base", "HEAD", ref)
    # Not known here: find it from the commits alone, in a scratch repo, then fetch that one commit's files.
    with tempfile.TemporaryDirectory() as tmp:
        git("init", "-q", "--bare", tmp)
        head = git("rev-parse", "HEAD")
        git("fetch", "-q", "--filter=tree:0", git("remote", "get-url", "origin"), f"{head}:refs/heads/fork", cwd=tmp)
        git("fetch", "-q", "--filter=tree:0", OFFICIAL, "main:refs/heads/official", cwd=tmp)
        base = git("merge-base", "fork", "official", cwd=tmp)
    git("fetch", "-q", "--no-tags", "--depth=1", OFFICIAL, base)
    return base


def at(commit, paths):
    """The text of each path at `commit`; a path it does not have is left out."""
    ask = "".join(f"{commit}:{p}\n" for p in paths).encode()
    data = subprocess.run(["git", "cat-file", "--batch"], cwd=ROOT, input=ask, capture_output=True, check=True).stdout
    texts, pos = {}, 0
    for path in paths:
        end = data.index(b"\n", pos)
        head, pos = data[pos:end].split(), end + 1
        if head[-1] == b"missing":
            continue
        size = int(head[2])
        texts[path] = data[pos : pos + size].decode("utf-8", "replace")
        pos += size + 1
    return texts


def text_problems(commit):
    """Rule 1."""
    files = [p for p in git("ls-tree", "--name-only", commit, f"{LOCALES}/").splitlines() if p.endswith(".json")]
    here = {p.relative_to(ROOT).as_posix() for p in (ROOT / LOCALES).glob("*.json")}
    found = [f"{p}: official has no such file; the fork's own go in {LOCALES}/fork/" for p in sorted(here - set(files))]
    for path, theirs in at(commit, files + list(NOTES)).items():
        file = ROOT / path
        ours = file.read_text(encoding="utf-8") if file.exists() else ""
        if ours == theirs:
            continue
        if path in NOTES:
            own = [line for line in ours.splitlines() if re.match(r"### |\| [A-Z]+-", line) and line not in theirs]
            home = NOTES[path]
        else:
            try:
                known = json.loads(theirs)
                own = [key for key, text in json.loads(ours or "{}").items() if known.get(key) != text]
            except ValueError as error:
                own = [f"not JSON: {error}"]
            home = f"{LOCALES}/fork/{file.name}"
        what = "; ".join(f"`{o[:70]}`" for o in own[:5]) + (f" and {len(own) - 5} more" if len(own) > 5 else "")
        found.append(f"{path}: not as official has it" + (f": {what}" if own else "") + f". The fork's text goes in {home}")
    return found


def cases(commit):
    """Rule 2: every `mod` line and list entry of the fork in an official file, as a line of the list file."""
    changed = [p for p in git("diff", "--name-only", "--diff-filter=M", commit, "--", "*.rs").splitlines()]
    found = set()
    for path, theirs in at(commit, changed).items():
        ours = (ROOT / path).read_text(encoding="utf-8")
        found |= {f"mod {path} {name}" for name in set(MOD.findall(ours)) - set(MOD.findall(theirs)) if name != "fork"}
        if entry := LISTS.get(path):
            found |= {f"entry {path} {name}" for name in set(entry.findall(ours)) - set(entry.findall(theirs))}
    return found


def main():
    if sys.argv[1:] not in (["--check"], ["--shrink"]):
        sys.exit(__doc__)
    commit = official_commit()
    if not commit:
        sys.exit("official-files: this branch shares no commit with official's main")
    lines = LIST.read_text(encoding="utf-8").splitlines()
    listed = {line for line in lines if line and not line.startswith("#")}
    found = cases(commit)
    if sys.argv[1] == "--shrink":
        gone = listed - found
        LIST.write_text("".join(f"{line}\n" for line in lines if line not in gone), encoding="utf-8")
        print(f"official-files: dropped {len(gone)} cases that are gone, {len(listed) - len(gone)} left")
        return
    problems = text_problems(commit)
    for case in sorted(found - listed):
        kind, path, name = case.split(" ", 2)
        home = "under that file's `mod fork;`" if kind == "mod" else "in the fork's own list"
        problems.append(f"{path}: the fork's {'`mod ' + name + ';`' if kind == 'mod' else 'entry `' + name + '`'} goes {home}")
    for case in sorted(listed - found):
        problems.append(f"fork/official-files.txt: `{case}` is gone from the code: run fork/official-files.py --shrink")
    for problem in problems:
        print(f"  - {problem}")
    if problems:
        sys.exit(f"official-files: {len(problems)} problem(s) against official {commit[:9]}")
    print(f"official-files: OK against official {commit[:9]} ({len(listed)} older cases left in fork/official-files.txt)")


if __name__ == "__main__":
    main()
