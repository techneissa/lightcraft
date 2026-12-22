#!/usr/bin/env python3
"""Merge official LightCraft into the fork. How an update goes: fork/merging.md.

    python3 -I fork/upstream.py start [commit]   merge official's main (or `commit`) on a new branch and settle what
                                                 needs no thought
    python3 -I fork/upstream.py settle           the Cargo files again, once a Cargo.toml was fixed by hand
    python3 -I fork/upstream.py lanes N          split what still clashes into N lists; write fork/merge-brief.md
    python3 -I fork/upstream.py check            after joining: is anything left over or lost?
    python3 -I fork/upstream.py finish [text]    one merge commit in place of the work-in-progress ones

`start` ends in a work-in-progress commit that still holds the clash markers, so that several agents can branch from it.
Nothing is pushed.
"""

import datetime
import re
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRAFT = "https://github.com/storytold/craft-libs"
FORK_CRAFT = "https://github.com/techneissa/craft-libs"
CRAFT_BRANCH = "refs/heads/lightcraft/fork-render-on-"
WIP = "WIP merge of official "
UNMARKED = "No markers, settle by hand: "
TEMPLATE = ROOT / "fork/merge-lanes.md"
BRIEF = ROOT / "fork/merge-brief.md"
OWN_COPIES = ROOT / "fork/own-copies.txt"

HUNK = re.compile(r"^<{7} [^\n]*\n(.*?)^\|{7}[^\n]*\n(.*?)^={7}\n(.*?)^>{7} [^\n]*\n", re.S | re.M)
MARKER = r"^(<<<<<<< |\|\|\|\|\|\|\| |>>>>>>> )"
FORK_BLOCK = re.compile(r"# BEGIN fork craft-libs.*?# END fork craft-libs\n", re.S)


def git(*args, check=True, stdin=None):
    out = subprocess.run(
        ["git", *args], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", errors="replace", input=stdin
    )
    if check and out.returncode != 0:
        sys.exit(f"upstream: git {' '.join(args[:4])} failed:\n{out.stderr.strip() or out.stdout.strip()}")
    return out.stdout.strip("\n") if check or out.returncode == 0 else ""


def lines(*args, **kw):
    return [line for line in git(*args, **kw).splitlines() if line]


def show_all(names):
    """The text of each `<commit>:<path>`, None for one that is not there."""
    ask = "".join(f"{name}\n" for name in names).encode()
    data = subprocess.run(["git", "cat-file", "--batch"], cwd=ROOT, input=ask, capture_output=True, check=True).stdout
    texts, pos = {}, 0
    for name in names:
        end = data.index(b"\n", pos)
        head, pos = data[pos:end].split(), end + 1
        if head[-1] == b"missing":
            texts[name] = None
            continue
        size = int(head[2])
        texts[name] = data[pos : pos + size].decode("utf-8", "replace")
        pos += size + 1
    return texts


def show(commit, path):
    """A file at a commit, or None."""
    return show_all([f"{commit}:{path}"])[f"{commit}:{path}"]


def need_clean_tree():
    if git("status", "--porcelain", "--untracked-files=no"):
        sys.exit("upstream: there are changes that are not committed; commit them first")


def wip_merge():
    """The work-in-progress merge under HEAD: (its commit, the fork's side, official's side)."""
    found = git("log", "-1", "--merges", f"--grep=^{WIP}", "--format=%H %P", "HEAD").split()
    if len(found) != 3:
        sys.exit("upstream: no work-in-progress merge on this branch (run `start` first)")
    return found


def clash_size(text):
    """(clashes, lines inside them)"""
    hunks = [m[0].count("\n") for m in HUNK.finditer(text)]
    return len(hunks), sum(hunks)


def marked(ref=None):
    """Files that hold clash markers, with their size."""
    names = lines("grep", "-lE", MARKER, *([ref] if ref else []), "--", check=False)
    if ref:
        texts = {name.split(":", 1)[1]: text for name, text in show_all(names).items()}
    else:
        texts = {name: (ROOT / name).read_text(encoding="utf-8", errors="replace") for name in names}
    return {path: size for path, text in texts.items() if (size := clash_size(text))[0]}


def tell(sizes):
    return f"{sum(n for n, _ in sizes.values())} clashes, {sum(s for _, s in sizes.values())} lines, in {len(sizes)} files"


# --- start ---------------------------------------------------------------------------------------------------------


def official_ref():
    for line in lines("config", "--get-regexp", r"^remote\..*\.url$", check=False):
        key, url = line.split(None, 1)
        if re.search(r"[:/]storytold/lightcraft(\.git)?/?$", url):
            return key[len("remote.") : -len(".url")]
    sys.exit("upstream: no remote points at github.com/storytold/lightcraft")


def craft_rev(commit):
    """The craft-libs commit official's Cargo.toml names (the most used one, should it name several)."""
    found = Counter(re.findall(rf'"{re.escape(CRAFT)}(?:\.git)?", rev = "([0-9a-f]{{7,40}})"', show(commit, "Cargo.toml") or ""))
    if not found:
        sys.exit(f"upstream: the Cargo.toml of {commit[:9]} names no craft-libs commit")
    return found.most_common(1)[0][0]


def fork_craft_head(rev, old):
    """The fork's craft-libs branch on official's commit `rev`; stops when there is none."""
    out = subprocess.run(["git", "ls-remote", FORK_CRAFT, CRAFT_BRANCH + "*"], cwd=ROOT, capture_output=True, text=True)
    if out.returncode != 0:
        sys.exit(f"upstream: could not read the branches of {FORK_CRAFT}:\n{out.stderr.strip()}")
    for line in out.stdout.splitlines():
        sha, ref = line.split("\t")
        base = ref[len(CRAFT_BRANCH) :]
        if len(base) >= 7 and rev.startswith(base):
            print(f"craft-libs: official is at {rev[:9]}; the fork's branch on it is at {sha[:9]}")
            return sha
    moved = f"moved craft-libs from {old[:9]} to {rev[:9]}" if old != rev else f"is on craft-libs {rev[:9]}"
    sys.exit(
        f"upstream: official {moved}, and techneissa/craft-libs has no branch lightcraft/fork-render-on-{rev[:8]}.\n"
        "Make it first (fork/craft-libs.md, steps 1 to 3), then run this again. Nothing was changed."
    )


def unmerged():
    """Files git left unmerged: path -> what each side did."""
    stages = defaultdict(set)
    for line in lines("ls-files", "-u"):
        head, path = line.split("\t", 1)
        stages[path].add(head.split()[2])
    names = {"13": "deleted by the fork, changed by official", "12": "changed by the fork, deleted by official"}
    names |= {"23": "added by both", "123": "changed by both"}
    return {path: names.get("".join(sorted(s)), "moved differently by the two sides") for path, s in stages.items()}


ITEM = re.compile(
    r"^\s*(?:pub(?:\([a-z]+\))? )?(?:const |async |unsafe )*(?:fn|struct|enum|trait|mod|static|const|type) (\w+)", re.M
)


def suspicious(ours, theirs, base, skip):
    """Files merged without a clash where an item got lost or came out twice."""
    both = set(lines("diff", "--name-only", base, ours, "--", "*.rs")) & set(lines("diff", "--name-only", base, theirs, "--", "*.rs"))
    paths, found = sorted(both - set(skip)), []
    texts = show_all([f"{c}:{p}" for p in paths for c in (base, ours, theirs)])
    for path in paths:
        file = ROOT / path
        sides = [texts[f"{c}:{path}"] for c in (base, ours, theirs)]
        if not file.exists() or None in sides:
            continue
        b, o, t = (Counter(ITEM.findall(s)) for s in sides)
        merged = Counter(ITEM.findall(file.read_text(encoding="utf-8")))
        lost = [n for n in o | t if not merged[n] and (o[n] > b[n] or t[n] > b[n] or (o[n] and t[n]))]
        twice = [n for n in merged if merged[n] > max(o[n], t[n], o[n] + t[n] - b[n])]
        if lost or twice:
            found.append(f"{path}:" + (f" lost {', '.join(lost)}" if lost else "") + (f" twice {', '.join(twice)}" if twice else ""))
    return found


def start(commit=None):
    need_clean_tree()
    remote = official_ref()
    if commit is None:
        git("fetch", "-q", remote, "main")
        commit = f"{remote}/main"
    ours, theirs = git("rev-parse", "HEAD"), git("rev-parse", "--verify", f"{commit}^{{commit}}")
    base = git("merge-base", ours, theirs)
    if base == theirs:
        print(f"nothing to do: official {theirs[:9]} is already in")
        return
    count = git("rev-list", "--count", "--no-merges", f"{ours}..{theirs}")
    craft = fork_craft_head(craft_rev(theirs), craft_rev(base))
    subprocess.run(["sh", str(ROOT / "fork/merge-tool.sh")], cwd=ROOT, check=True)

    name = branch = f"merge/upstream-{datetime.date.today()}"
    n = 1
    while git("rev-parse", "-q", "--verify", f"refs/heads/{branch}", check=False):
        n += 1
        branch = f"{name}-{n}"
    git("switch", "-q", "-c", branch)
    print(f"on the new branch {branch}: merging official {theirs[:9]} ({count} commits)")
    # its exit code only says that something clashed; without MERGE_HEAD it did not merge at all
    merge = subprocess.run(
        ["git", "-c", "merge.conflictStyle=diff3", "merge", "--no-ff", "--no-commit", theirs], cwd=ROOT, capture_output=True, text=True
    )
    if not git("rev-parse", "-q", "--verify", "MERGE_HEAD", check=False):
        sys.exit(f"upstream: the merge did not start:\n{merge.stdout}{merge.stderr}")
    clashing, before = unmerged(), marked()
    known = len(re.findall(r"using previous resolution", merge.stdout + merge.stderr))
    print(f"after the merge: {tell(before)}; {len(clashing) - len(before.keys() & clashing.keys())} more without markers")
    if known:
        print(f"{known} files settled as they were last time (git's rerere): read them, they are not in the lists")

    settle(ours, theirs, craft)
    left = marked()
    cargo = {p for p in clashing if Path(p).name in ("Cargo.toml", "Cargo.lock")}
    unmarked = {p: why for p, why in clashing.items() if p not in left and p not in cargo}
    for line in (odd := suspicious(ours, theirs, base, left)):
        print(f"merged without a clash, but look at it: {line}")
    git("add", "-u")
    if left or unmarked:
        body = [f"{WIP}{theirs[:9]}: clash markers still in place", "", "`python3 -I fork/upstream.py finish` replaces it by one merge commit."]
        body += [""] + [f"{UNMARKED}{p} ({why})" for p, why in sorted(unmarked.items())]
        body += [f"Look at: {line}" for line in odd]
        git("commit", "-q", "-F", "-", stdin="\n".join(body).rstrip() + "\n")
        print(f"left to settle: {tell(left)}; {len(unmarked)} files without markers")
        print("next: python3 -I fork/upstream.py lanes N   (or settle them yourself, commit, then `check`)")
    else:
        git("commit", "-q", "-F", "-", stdin=message(ours, theirs))
        print("nothing left to settle: the merge is committed. Next: python3 -I fork/upstream.py check")


# --- the Cargo files -----------------------------------------------------------------------------------------------


TABLE = re.compile(r"^\s*(\[[^\n]+\])\s*(?:#.*)?$", re.M)
# the tables whose lines are official's; a clash in any other one (features, lints, profiles) needs a reader
DEPENDENCIES = re.compile(r"^\[(\[)?([\w'\"().=, -]+\.)*((dev-|build-)?dependencies|patch)\b")


def toml_entries(text, table):
    """[((table, key), text)] of a piece of TOML that starts inside `table`, comments with the entry below them (a
    table's own line has the key None); None when it is not whole entries."""
    out, comment, value, depth = [], "", "", 0
    for line in text.splitlines(keepends=True):
        code = re.sub(r'"[^"\n]*"', '""', line).split("#", 1)[0]
        if depth:
            value += line
        elif head := TABLE.match(line):
            table = head[1]
            out.append(((table, None), comment + line))
            comment = ""
            continue
        elif key := re.match(r'\s*((?:[\w-]+|"[^"]*")(?:\s*\.\s*[\w-]+)*)\s*=', line):
            name, value = (table, key[1]), comment + line
            comment = ""
        elif not line.strip() or line.lstrip().startswith("#"):
            comment += line
            continue
        else:
            return None
        depth += code.count("[") + code.count("{") - code.count("]") - code.count("}")
        if depth < 0:
            return None
        if not depth:
            out.append((name, value))
    return None if depth else out + ([((table, comment), comment)] if comment.strip() else [])


def dependencies(node, path=()):
    """Every dependency of a parsed Cargo.toml: its place -> its value"""
    out = {}
    for key, value in node.items() if isinstance(node, dict) else ():
        if "dependencies" in key or key == "patch":
            sets = value.items() if key == "patch" else [("", value)]
            out |= {(*path, key, name, dep): spec for name, deps in sets for dep, spec in deps.items()}
        else:
            out |= dependencies(value, (*path, key))
    return out


def sound(text, base, ours, theirs):
    """Does a settled Cargo.toml hold official's dependencies, and the fork's own, each in its place?"""
    try:
        import tomllib
    except ImportError:  # Python before 3.11
        return True
    try:
        now, was, mine, official = (dependencies(tomllib.loads(t or "")) for t in (HUNK.sub(lambda m: m[3], text), base, ours, theirs))
    except tomllib.TOMLDecodeError:
        return False
    own = {k for k in mine.keys() - was.keys() - official.keys() if "patch" not in k}
    dropped = was.keys() - mine.keys()  # by the fork, on purpose
    return (official.keys() - dropped) | own <= now.keys()


def official_lines(path, text):
    """A Cargo.toml with its clashes settled: official's dependency lines, plus the entries only the fork has."""
    dropped = []

    def one(m):
        table = next(reversed(TABLE.findall(text, 0, m.start())), "")
        rest = text[m.end() :]
        ours, base, theirs = (toml_entries(side, table) for side in m.groups())
        if ours is None or base is None or theirs is None:
            return m[0]
        was, now = dict(base), dict(theirs)
        result, after, taken = list(theirs), None, []
        for name, entry in ours:
            changed = entry != was.get(name) and entry != now.get(name)
            if (name in now or name in was) and changed:
                if not DEPENDENCIES.match(name[0]):
                    return m[0]
                if "/craft-libs" not in entry:
                    taken.append(entry.strip())
            if name not in now and name not in was:
                same = [i for i, (n, _) in enumerate(result) if n == after and n[0] == name[0]]
                same = same or [i for i, (n, _) in enumerate(result) if n[0] == name[0]]
                # a table only the fork has goes last; an entry of the table the clash starts in goes before the next one
                at = same[-1] + 1 if same else len(result) if name[1] is None else 0
                result.insert(at, (name, entry))
            after = name
        ends = theirs[-1][0][0] if theirs else table
        if result and result[-1][0][0] != ends and re.match(r"(\s*#.*\n|\s*\n)*\s*[^\s\[#]", rest):
            return m[0]  # what follows would end up in the fork's table
        dropped.extend(taken)
        return "".join(entry for _, entry in result)

    settled = HUNK.sub(one, text)
    for entry in dropped:
        print(f"{path}: official's line instead of the fork's `{entry}`")
    return settled


def official_craft(text, official):
    """Craft-libs lines as official has them, without the fork's block (craft-libs-patch.py writes that one again)."""
    theirs = {line.split("=", 1)[0].strip(): line for line in official.splitlines(keepends=True) if CRAFT in line}
    revs = re.findall(r'rev = "([0-9a-f]+)"', "".join(theirs.values()))
    count = 0

    def one(line):
        nonlocal count
        if FORK_CRAFT not in line:
            return line
        count += 1
        moved = line.replace(FORK_CRAFT, CRAFT)
        return theirs.get(line.split("=", 1)[0].strip(), re.sub(r'rev = "[0-9a-f]+"', f'rev = "{revs[0]}"', moved) if revs else moved)

    text = "".join(one(line) for line in FORK_BLOCK.sub("", text).splitlines(keepends=True))
    return text, count


def packages(lock):
    """The [[package]] entries of a Cargo.lock: (name, version) -> entry"""
    out = {}
    for entry in (lock or "").split("[[package]]\n")[1:]:
        name, version = re.search(r'^name = "(.+)"', entry, re.M)[1], re.search(r'^version = "(.+)"', entry, re.M)[1]
        out[name, version] = entry.split("\n[metadata]")[0].rstrip("\n") + "\n"
    return out


def compatible(version):
    """What cargo treats as one version: 1.x, 0.4.x, 0.0.3"""
    parts = version.split("+")[0].split("-")[0].split(".")
    return tuple(parts[: next((i for i, p in enumerate(parts) if p != "0"), 2) + 1])


def settle(ours=None, theirs=None, craft=None):
    if ours is None:
        _, ours, theirs = wip_merge()
        craft = fork_craft_head(craft_rev(theirs), craft_rev(git("merge-base", ours, theirs)))
    open_files, solved, craft_lines = {}, 0, 0
    for path in sorted(set(lines("ls-files", "--", "Cargo.toml", "**/Cargo.toml"))):
        file = ROOT / path
        if not file.exists():
            continue
        text = before = file.read_text(encoding="utf-8")
        clashes = clash_size(text)[0]
        if clashes:
            text = official_lines(path, text)
            if not sound(text, *(show(c, path) for c in (git("merge-base", ours, theirs), ours, theirs))):
                print(f"{path}: could not settle it safely, its clashes stay")
                text = before
        text, count = official_craft(text, show(theirs, path) or "")
        craft_lines += count
        if re.search(MARKER, text, re.M):
            open_files[file] = text
        solved += clashes - clash_size(text)[0]
        if text != before:
            file.write_text(text, encoding="utf-8")
    print(f"Cargo.toml files: {solved} clashes settled, {craft_lines} more craft-libs lines put back to official's")

    # Cargo.lock is never merged: official's, plus the packages only the fork uses, at the version they had.
    lock, own = show(theirs, "Cargo.lock"), packages(show(ours, "Cargo.lock"))
    known = {(name, compatible(version)) for name, version in packages(lock)}
    extra = {k: e for k, e in own.items() if (k[0], compatible(k[1])) not in known and "source = " in e and "/craft-libs" not in e}
    body, metadata, tail = lock.rstrip("\n").partition("\n[metadata]")
    (ROOT / "Cargo.lock").write_text(
        body + "\n" + "".join(f"\n[[package]]\n{e}" for e in extra.values()) + (metadata + tail + "\n" if metadata else ""),
        encoding="utf-8",
    )
    subprocess.run([sys.executable, "-I", str(ROOT / "fork/craft-libs-patch.py"), craft], cwd=ROOT, check=True)
    # cargo cannot read a marked file: it gets official's side of what is still open, and the markers come back after
    # (what is left open are features and settings, which the lock does not depend on)
    for file in open_files:
        open_files[file] = file.read_text(encoding="utf-8")
        file.write_text(HUNK.sub(lambda m: m[3], open_files[file]), encoding="utf-8")
    try:
        out = subprocess.run(["cargo", "metadata", "--format-version", "1"], cwd=ROOT, capture_output=True, text=True)
    finally:
        for file, text in open_files.items():
            file.write_text(text, encoding="utf-8")
    if out.returncode != 0:
        print(f"Cargo.lock: official's; cargo could not refresh it. Fix this, then run `settle`:\n{out.stderr.strip()[-1500:]}")
        return
    now = packages((ROOT / "Cargo.lock").read_text(encoding="utf-8"))
    print(f"Cargo.lock: official's, refreshed; {len(extra.keys() & now.keys())} packages only the fork uses keep their version")
    names = {name for name, _ in extra}
    if fresh := sorted(f"{n} {v}" for n, v in now.keys() - packages(lock).keys() - extra.keys() if n in names):
        print(f"Cargo.lock: other versions than before: {', '.join(fresh)}")


# --- lanes ---------------------------------------------------------------------------------------------------------


def place(path, layers):
    """Where a file sits, lowest layer first: (layer, crate, path)"""
    parts = path.split("/")
    if parts[0] == "crates" and len(parts) > 2:
        return layers.get(parts[1], 5), parts[1], path
    if parts[0] in ("apps", "xtask"):
        return 6, parts[1] if parts[0] == "apps" else "xtask", path
    return 7, "notes and the rest", path


def split(weights, n):
    """Cut a list into n runs of about equal weight: the end of each run."""
    total = [0]
    for w in weights:
        total.append(total[-1] + w)
    size = len(weights)
    best = [[float("inf")] * (size + 1) for _ in range(n + 1)]
    cut = [[0] * (size + 1) for _ in range(n + 1)]
    best[0][0] = 0
    for k in range(1, n + 1):
        for end in range(k, size + 1):
            for begin in range(k - 1, end):
                cost = best[k - 1][begin] + (total[end] - total[begin]) ** 2
                if cost < best[k][end]:
                    best[k][end], cut[k][end] = cost, begin
    ends, end = [], size
    for k in range(n, 0, -1):
        ends.append(end)
        end = cut[k][end]
    return ends[::-1]


def lanes(n):
    need_clean_tree()
    commit, ours, theirs = wip_merge()
    table = (ROOT / "xtask/src/layers.rs").read_text(encoding="utf-8")
    layers = {name: int(layer) for name, layer in re.findall(r'\("([\w-]+)", Class::Layer\((\d)\)\)', table)}
    todo = {p: (size, f"{size[0]}") for p, size in marked("HEAD").items()}
    for path, why in re.findall(rf"^{UNMARKED}(.+) \((.+)\)$", git("log", "-1", "--format=%B", commit), re.M):
        todo.setdefault(path, ((1, 20), why))
    if not todo:
        sys.exit("upstream: no file clashes any more; next is `check`")
    files = sorted(todo, key=lambda p: place(p, layers))
    n = min(n, len(files))
    text, begin = "", 0
    # reading a clash costs about as much as eight lines of it
    for i, end in enumerate(split([todo[p][0][1] + 8 * todo[p][0][0] for p in files], n)):
        part, begin = files[begin:end], end
        crates = ", ".join(dict.fromkeys(place(p, layers)[1] for p in part))
        clashes, size = (sum(todo[p][0][k] for p in part) for k in (0, 1))
        letter = chr(ord("A") + i)
        print(f"lane {letter}: {len(part):3} files {clashes:4} clashes {size:6} lines  {crates}")
        text += f"\n### Lane {letter}: {crates}\n\n" + "".join(f"- `{p}` ({todo[p][1]})\n" for p in part)
    base = git("merge-base", ours, theirs)
    brief = TEMPLATE.read_text(encoding="utf-8")
    brief = brief.split("<!-- template -->\n", 1)[-1]
    facts = {"OFFICIAL": theirs[:9], "FORK": ours[:9], "BASE": base[:9], "BRANCH": git("branch", "--show-current")}
    for key, value in facts.items():
        brief = brief.replace("{{" + key + "}}", value)
    BRIEF.write_text(brief.replace("{{LISTS}}", text.strip("\n")), encoding="utf-8")
    git("add", str(BRIEF))
    if git("diff", "--cached", "--name-only"):
        git("commit", "-q", "-m", f"WIP: the brief for {n} lanes")
    print(f"wrote and committed {BRIEF.relative_to(ROOT)} ({len(files)} files). Next: one agent per lane, each from this commit")


# --- check ---------------------------------------------------------------------------------------------------------


def tests(ref):
    """Every test: name -> the files that have one of that name"""
    found, wanted = defaultdict(list), None
    out = git("grep", "-nE", "-A8", r"^\s*#\[(\w+::)*test(\(.*\))?\]", ref, "--", "*.rs", check=False)
    for line in out.splitlines():
        m = re.match(r"[^:]+:(.+?\.rs)[:-]\d+[:-](.*)$", line)
        if not m:
            wanted = None
        elif re.match(r"\s*#\[(\w+::)*test\b", m[2]):
            wanted = m[1]
        elif wanted and (fn := re.match(r"\s*(?:pub(?:\([a-z]+\))? )?(?:async )?fn (\w+)", m[2])):
            found[fn[1]].append(wanted)
            wanted = None
    return found


def tracker_rows(text):
    return dict(re.findall(r"^\| ((?:LRC?|MENU|KEYC?)-[A-Z0-9-]+) (\|.*)$", text or "", re.M))


def check():
    _, ours, theirs = wip_merge()
    base, bad = git("merge-base", ours, theirs), 0

    left = marked("HEAD")
    print(f"markers: {tell(left) if left else 'none left'}")
    for path, (clashes, _) in left.items():
        print(f"  - {path} ({clashes})")
    bad += len(left)

    sides = {name: tests(ref) for name, ref in (("base", base), ("fork", ours), ("official", theirs), ("now", "HEAD"))}
    gone = defaultdict(list)
    for name in sides["fork"].keys() | sides["official"].keys():
        was, o, t, now = (sides[s].get(name, []) for s in ("base", "fork", "official", "now"))
        if len(now) < len(o) + len(t) - len(was):
            for side, there in (("fork", o), ("official", t)):
                for path in sorted(set(there) - set(now)):
                    gone[side, path].append(name)
    print(f"tests: {sum(map(len, sides['now'].values()))} now; gone from a side: {sum(map(len, gone.values()))}")
    for (side, path), names in sorted(gone.items()):
        print(f"  - {side}, {path}: {', '.join(sorted(names))}")

    lock = show("HEAD", "Cargo.lock") or ""
    sources = sorted(set(re.findall(r'^source = "(git\+[^"]*/craft-libs[^"]*)"', lock, re.M)))
    print(f"Cargo.lock: {len(sources)} craft-libs source" + ("" if len(sources) == 1 else "s, expected one:"))
    if len(sources) != 1:
        bad += 1
        print("".join(f"  - {s}\n" for s in sources), end="")

    copies = [line.split() for line in OWN_COPIES.read_text(encoding="utf-8").splitlines() if line and line[0] != "#"]
    changed = [(o, f) for o, f in copies if git("diff", "--name-only", base, theirs, "--", o)]
    print(f"own copies: official changed {len(changed)} of {len(copies)}")
    for official, fork in changed:
        print(f"  - {official} (the fork's: {fork}); take what the fork lacks:")
        print(git("diff", base, theirs, "--", official))

    doc = "docs/parity-checklist.md"
    was, now, own = tracker_rows(show(base, doc)), tracker_rows(show(theirs, doc)), tracker_rows(show("HEAD", f"fork/{Path(doc).name}"))
    rows = sorted(i for i in own if i in now and now[i] != was.get(i))
    print(f"tracker: official changed {len(rows)} rows the fork has its own version of" + (f": {', '.join(rows)}" if rows else ""))

    bad += subprocess.run([sys.executable, "-I", str(ROOT / "fork/official-files.py"), "--check"], cwd=ROOT).returncode != 0
    if bad:
        sys.exit("check: not ready yet, see above")
    print("check: nothing left over. Each test above that is gone needs a reason in the merge reply")


# --- finish --------------------------------------------------------------------------------------------------------


def message(ours, theirs, text=""):
    count = git("rev-list", "--count", "--no-merges", f"{ours}..{theirs}")
    return f"Merge official LightCraft ({count} commits, up to {theirs[:9]}) into custom\n" + (f"\n{text.strip()}\n" if text else "")


def finish(text=""):
    need_clean_tree()
    if git("rev-parse", "-q", "--verify", "MERGE_HEAD", check=False):
        sys.exit("upstream: a merge is still open; commit it first")
    _, ours, theirs = wip_merge()
    if left := marked("HEAD"):
        sys.exit(f"upstream: not finished, {tell(left)} still marked")
    # work that reached the fork meanwhile and was merged in here stays behind the fork's side
    for ref in ("refs/heads/custom", "refs/remotes/mine/custom"):
        newer = git("rev-parse", "-q", "--verify", ref, check=False)
        inside = lambda a, b: subprocess.run(["git", "merge-base", "--is-ancestor", a, b], cwd=ROOT).returncode == 0
        if newer and inside(ours, newer) and inside(newer, "HEAD"):
            ours = newer
    if BRIEF.exists():
        git("rm", "-q", str(BRIEF))
        git("commit", "-q", "-m", "WIP: the brief is done")
    old = git("rev-parse", "HEAD")
    new = git("commit-tree", f"{old}^{{tree}}", "-p", ours, "-p", theirs, "-F", "-", stdin=message(ours, theirs, text))
    trees = [git("rev-parse", f"{c}^{{tree}}") for c in (old, new)]
    print(f"tree of the work so far  {trees[0]}\ntree of the merge commit {trees[1]}")
    if trees[0] != trees[1]:
        sys.exit("upstream: the trees differ; nothing was changed")
    git("reset", "-q", "--soft", new)
    count = git("rev-list", "--count", f"{ours}..{old}", f"^{theirs}")
    print(f"identical. {git('branch', '--show-current')} is now {new[:9]}, one merge of {ours[:9]} and {theirs[:9]}, in place of {count} commits")
    print(f"(the old head was {old[:9]})")


def main():
    args = sys.argv[1:]
    step = args.pop(0) if args else ""
    if step == "start" and len(args) <= 1:
        start(*args)
    elif step == "settle" and not args:
        settle()
    elif step == "lanes" and len(args) == 1 and args[0].isdigit() and 1 <= int(args[0]) <= 26:
        lanes(int(args[0]))
    elif step == "check" and not args:
        check()
    elif step == "finish" and len(args) <= 1:
        finish(*args)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
