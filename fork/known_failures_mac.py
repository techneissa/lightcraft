#!/usr/bin/env python3
"""Skips the tests that always fail on a Mac, fork/known-failures-mac.txt, so a red run means a new failure.

    python3 -I fork/known_failures_mac.py <test program> <its arguments>   cargo's test runner (fork/build_slot.py)
    python3 -I fork/known_failures_mac.py --check [commit]                 has the list grown since `commit`?

The runner says how many tests it left out. A listed test named in full still runs: `fork/cargo.sh test -p <crate> --lib
-- --exact <test>` shows whether it passes now; then its line goes. The list only shrinks: `fork/cargo.sh` refuses to
test, and Fork CI fails, when a line was added. Tests: `python3 -I fork/test_build_slot.py`.
"""

import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LIST = "fork/known-failures-mac.txt"
TAKES_VALUE = {"--test-threads", "--skip", "--color", "--format", "--logfile", "--shuffle-seed", "-Z"}


def entries(text):
    """{(package, test path)} of a list: `<package> <test path>` on a line, `#` before a comment."""
    rows = (line.split("#", 1)[0].split() for line in text.splitlines())
    return {tuple(row) for row in rows if row}


def run(program, args):
    package = os.environ.get("CARGO_PKG_NAME", "")
    known = {test for name, test in entries((ROOT / LIST).read_text(encoding="utf-8")) if name == package}
    # cargo keeps test programs there (target/debug/deps before Rust 1.100); `cargo run` programs pass through
    if not known or not re.search(r"/deps/|/build/.*/out/", program):
        os.execv(program, [program, *args])
    if "--list" in args:  # nextest asks for the names first
        out = subprocess.run([program, *args], stdout=subprocess.PIPE, text=True)
        print("".join(line for line in out.stdout.splitlines(True) if line.rsplit(": ", 1)[0] not in known), end="")
        return out.returncode
    names = subprocess.run([program, "--list", "--format", "terse"], stdout=subprocess.PIPE, text=True).stdout
    names = {line.rsplit(": ", 1)[0] for line in names.splitlines() if line.endswith(": test")}
    exact = "--exact" in args
    filters = [a for i, a in enumerate(args) if not a.startswith("-") and (i == 0 or args[i - 1] not in TAKES_VALUE)]
    skip = []
    for test in sorted((known & names) - set(filters)):
        if filters and (exact or not any(f in test for f in filters)):
            continue
        if not exact and any(test in other for other in names - {test}):
            print(f"known failures on a Mac: {test} is part of another test's name, so it runs", flush=True)
            continue
        skip.append(test)
    if skip:
        print(f"known failures on a Mac: {len(skip)} tests of {package} left out ({LIST})", flush=True)
    os.execv(program, [program, *args, *(a for test in skip for a in ("--skip", test))])


def git(*args):
    out = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, text=True)
    return out.stdout.strip() if out.returncode == 0 else ""


def before():
    """The commit to compare with: on GitHub the one before the push, here where this branch left `custom`."""
    if event := os.environ.get("GITHUB_EVENT_PATH"):
        sha = json.loads(Path(event).read_text(encoding="utf-8")).get("before") or "refs/heads/custom"
        git("fetch", "-q", "--no-tags", "--depth=1", "origin", sha)
        return git("rev-parse", "-q", "--verify", "FETCH_HEAD")
    for ref in ("mine/custom", "origin/custom"):
        if base := git("merge-base", "HEAD", ref):
            return base
    return ""


def added(commit=None):
    """The lines that are new since `commit`; none when it had no list yet."""
    commit = commit or before()
    if not commit or not git("ls-tree", commit, LIST):
        return []
    was = entries(git("show", f"{commit}:{LIST}"))
    return sorted(" ".join(row) for row in entries((ROOT / LIST).read_text(encoding="utf-8")) - was)


def check(commit=None):
    new = added(commit)
    for row in new:
        print(f"  - {row}")
    if new:
        sys.exit(f"{LIST} only shrinks: fix these tests instead of listing them")


if __name__ == "__main__":
    if sys.argv[1:2] == ["--check"]:
        check(*sys.argv[2:3])
    elif len(sys.argv) > 1:
        sys.exit(run(sys.argv[1], sys.argv[2:]))
    else:
        sys.exit(__doc__)
