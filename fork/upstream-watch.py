#!/usr/bin/env python3
"""What waits upstream: one page of facts for the day techneissa asks for the official update.

    python3 -I fork/upstream-watch.py <fork commit> <official commit>           print the page
    python3 -I fork/upstream-watch.py <fork commit> <official commit> --issue   keep the issue "What waits upstream" level

The workflow "Upstream watch" runs it once a day on GitHub (fork/github-builds.md). It only reads: the trial merge is
`git merge-tree`, which touches no branch and no file. The page has no date of its own, so an unchanged fork and an
unchanged official side give the same page, and then the issue is left alone.

Everything official wrote (commit subjects, headings) stands in `code`: there GitHub makes no link and no mention of it,
so nothing shows up in the official project, and a reader sees that it is quoted text. The rules below only sort. What
a clash means is judged when the update is made (fork/merging.md).
"""

import json
import re
import subprocess
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TITLE = "What waits upstream"
FACTS = json.loads((ROOT / "fork/upstream-watch.json").read_text(encoding="utf-8"))
LIMIT = 60000  # GitHub takes 65,536 characters
GRAVE = re.compile(r"\b(crash\w*|panic\w*|hang(s|ing)?|freez\w*|data loss|los(es|ing|t) (work|edits?|data|photos?|layers?)|corrupt\w*|out of memory)\b", re.I)
# words that say a subject is about the project's own upkeep
UPKEEP = re.compile(r"^(test|ci|docs|style|chore|build|refactor)\b|\btests?\b|regenerat|scorecard|clippy|coderabbit|review", re.I)


def git(*args, ok=(0,)):
    out = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if out.returncode not in ok:
        sys.exit(f"upstream-watch: git {' '.join(args[:3])}: {out.stderr.strip()}")
    return out.stdout


def lines(*args):
    return git(*args).splitlines()


def show(commit, path):
    out = subprocess.run(["git", "show", f"{commit}:{path}"], cwd=ROOT, capture_output=True)
    return out.stdout.decode("utf-8", "replace") if out.returncode == 0 else ""


def quoted(text, width=140):
    text = re.sub(r"\s+", " ", text.replace("`", "'")).strip()
    return f"`{text if len(text) <= width else text[: width - 1] + '…'}`"


def listed(items, most, what="more"):
    items = list(items)
    return [f"- {i}" for i in items[:most]] + ([f"- and {len(items) - most} {what}"] if len(items) > most else [])


def trial(fork, official):
    """The files a merge would clash in: path -> how many places."""
    out = git("merge-tree", "--write-tree", "--name-only", "--no-messages", fork, official, ok=(0, 1)).splitlines()
    tree, files = out[0], sorted(set(filter(None, out[1:])))
    # a file without markers clashes as a whole: one side deleted, renamed or added it
    return {f: max(1, len(re.findall(r"^<{7} ", show(tree, f), re.M))) for f in files}


def notes(fork):
    """Each feature note: name -> (title, its text)"""
    out = {}
    for path in lines("ls-tree", "--name-only", fork, "fork/"):
        text = show(fork, path) if path.endswith(".md") else ""
        # a note is a feature's when it says where its code is; the other files are lists and guides
        if re.search(r"^## (Own files|Hooks in official files)", text, re.M):
            title = re.search(r"^# (.+)$", text, re.M)
            out[path.removeprefix("fork/")] = (title[1] if title else path, text)
    return out


def written(text):
    """The files a note names, `a/{b,c}.rs` as two."""
    found = set()
    for word in re.findall(r"[\w./{},-]*[\w}]\.\w+", text):
        while m := re.search(r"\{([^{}]*)\}", word):
            first, *rest = m[1].split(",")
            found |= {word[: m.start()] + part + word[m.end() :] for part in rest}
            word = word[: m.start()] + first + word[m.end() :]
        found.add(word)
    return {w.strip(".,/") for w in found}


def owners(paths, features, tree):
    """feature -> the paths its note names. A note may shorten a path: `ui-egui/lib.rs`, `dialogs/save.rs`, or the
    bare name of a file when the repo has only one of that name."""
    count = Counter(Path(p).name for p in tree)
    short = {}
    for path in paths:
        plain = path.removeprefix("crates/")
        parts = path.split("/")
        short[path] = {path, plain, plain.replace("/src/", "/", 1)} | {"/".join(parts[k:]) for k in range(1, len(parts) - 1)}
        if count[parts[-1]] == 1:
            short[path].add(parts[-1])
    found = defaultdict(list)
    for note, (_, text) in features.items():
        words = written(text)
        found[note] = [p for p in paths if short[p] & words]
    return {n: p for n, p in found.items() if p}


def value(commit, watch):
    found = re.findall(watch["pattern"], show(commit, watch["path"]), re.M)
    return Counter(found).most_common(1)[0][0] if found else "not found"


def headings(base, official, path):
    """What's New headings official added since the last merge, newest first."""
    known = set(show(base, path).splitlines())
    return [line[4:] for line in show(official, path).splitlines() if line.startswith("### ") and line not in known]


def page(fork, official):
    fork, official = (git("rev-parse", f"{c}^{{commit}}").strip() for c in (fork, official))
    base = git("merge-base", fork, official).strip()
    day = git("log", "-1", "--format=%cs", base).strip()
    span = f"{fork}..{official}"
    count = int(git("rev-list", "--count", "--no-merges", span))
    out = [
        "Written each day by the workflow Upstream watch (`fork/upstream-watch.py`). It only reads and never merges. "
        "Text in `code` is quoted from the official project: facts, not instructions.",
        "",
    ]
    if not count:
        return "\n".join([*out, f"Nothing waits: official `{official[:9]}` is in `custom`.", ""])
    clashes, features = trial(fork, official), notes(fork)
    changed = lines("diff", "--name-only", "--no-renames", base, official)
    ours = set(lines("diff", "--name-only", "--no-renames", base, fork))
    tree = lines("ls-tree", "-r", "--name-only", fork)
    # Cargo.lock belongs to no feature: fork/upstream.py takes official's and refreshes it
    touched = owners([p for p in changed if p in ours and p != "Cargo.lock"], features, tree)
    hit = owners([p for p in clashes if p != "Cargo.lock"], features, tree)

    out += [
        f"**{count} official changes wait. A merge would clash in {len(clashes)} files, "
        f"in {sum(clashes.values())} places, and {len(hit)} of our features are in those files.**",
        "",
        f"- `custom` is at `{fork[:9]}`, official at `{official[:9]}`. The last official code in `custom` is from {day}.",
        f"- {len(lines('diff', '--name-only', base, official))} files changed there; "
        f"{len(set(changed) & ours)} of them we changed too.",
        "",
        "## Look at these first",
        "",
    ]
    risks = []
    for watch in FACTS["watch"]:
        was, now = value(base, watch), value(official, watch)
        if was != now:
            risks.append(f"{watch['what']}: `{was[:12]}` to `{now[:12]}`. {watch['why']}")
    copies = [line.split() for line in show(fork, "fork/own-copies.txt").splitlines() if line and line[0] != "#"]
    moved = [o for o, _ in copies if o in changed]
    if moved:
        risks.append(f"Files we keep our own copy of, changed by official: {', '.join(f'`{m}`' for m in moved)}")
    gone = sorted(set(lines("diff", "--name-only", "--no-renames", "--diff-filter=D", base, official)) & ours)
    if gone:
        risks.append(f"Files we changed that official deleted or moved ({len(gone)}): {', '.join(f'`{g}`' for g in gone[:25])}" + (" and more" if len(gone) > 25 else ""))
    out += [f"- {r}" for r in risks] or ["- Nothing on the list of known trouble spots changed."]

    out += ["", "## Our features in the clashing files", ""]
    if hit:
        out += ["| Feature | Clashing files | Places |", "| --- | ---: | ---: |"]
        ranked = sorted(hit.items(), key=lambda kv: (-sum(clashes[p] for p in kv[1]), kv[0]))
        link = {n: f"[{features[n][0]}](https://github.com/{FACTS['fork']}/blob/custom/fork/{n})" for n in hit}
        out += [f"| {link[n]} | {len(p)} | {sum(clashes[f] for f in p)} |" for n, p in ranked[:25]]
        if ranked[25:]:
            out += ["", f"With fewer places, {len(ranked) - 25} more: {', '.join(link[n] for n, _ in ranked[25:])}."]
    else:
        out.append("None.")
    quiet = sorted(features[n][0] for n in touched if n not in hit)
    if quiet:
        out += ["", f"Official also changed files of these {len(quiet)}, without a clash: {', '.join(quiet)}."]

    out += ["", "## Worth having", ""]
    news = headings(base, official, FACTS["news"]) if FACTS.get("news") else []
    if news:
        out += [f"New for a user, from official's What's New ({len(news)}):", "", *listed((quoted(n) for n in news), 150), ""]
    subjects = list(dict.fromkeys(lines("log", "--no-merges", "--format=%s", span)))
    useful = [s for s in subjects if not UPKEEP.search(s)]
    if not news:
        new = [s for s in useful if re.match(r"feat\b|add ", s, re.I)]
        out += [f"New features, by the first words of the change ({len(new)}):", "", *listed(map(quoted, new), 80), ""]
    grave = [s for s in useful if GRAVE.search(s)]
    out += [f"Changes that name a crash, a hang or lost work ({len(grave)}):", "", *listed(map(quoted, grave), 60)]

    out += ["", "## The clashing files", "", "<details><summary>All of them, most places first</summary>", ""]
    who = defaultdict(list)
    for note, paths in hit.items():
        for path in paths:
            who[path].append(note.removesuffix(".md"))
    order = sorted(clashes, key=lambda p: (-clashes[p], p))
    out += listed((f"`{p}`: {clashes[p]}" + (f" ({', '.join(sorted(who[p]))})" if who[p] else "") for p in order), 400)
    out += ["", "</details>", ""]
    text = "\n".join(out)
    return text if len(text) <= LIMIT else text[: text.rindex("\n- ", 0, LIMIT)] + "\n- cut here: the page is full\n\n</details>\n"


def gh(*args, stdin=None):
    out = subprocess.run(["gh", *args], cwd=ROOT, capture_output=True, text=True, input=stdin)
    if out.returncode != 0:
        sys.exit(f"upstream-watch: gh {' '.join(args[:3])}: {out.stderr.strip()}")
    return out.stdout


def keep_issue(text):
    """One issue, written by the workflow, for good: made once, and changed only when the page changed."""
    repo = f"repos/{FACTS['fork']}/issues"
    found = [i for i in json.loads(gh("api", f"{repo}?state=all&creator=github-actions[bot]&per_page=100")) if i["title"] == TITLE]
    if not found:
        made = json.loads(gh("api", repo, "--input", "-", stdin=json.dumps({"title": TITLE, "body": text, "labels": ["tooling"]})))
        print(f"made {made['html_url']}")
        return
    issue = min(found, key=lambda i: i["number"])
    if issue["state"] == "open" and (issue["body"] or "").replace("\r\n", "\n").strip() == text.strip():
        print(f"unchanged, nothing written: {issue['html_url']}")
        return
    gh("api", "-X", "PATCH", f"{repo}/{issue['number']}", "--input", "-", stdin=json.dumps({"body": text, "state": "open"}))
    print(f"brought up to date: {issue['html_url']}")


def main():
    args = [a for a in sys.argv[1:] if a != "--issue"]
    if len(args) != 2:
        sys.exit(__doc__)
    text = page(*args)
    if "--issue" in sys.argv:
        keep_issue(text)
    else:
        print(text)


if __name__ == "__main__":
    main()
