#!/usr/bin/env python3
"""Runs cargo in a build folder that all worktrees share, and never on another worktree's code (fork/cargo.sh).

Cargo names a crate by its place inside the repo and judges a file by its date. In a shared build folder it therefore
takes another worktree's finished crate for this one's. This script:

1. takes a free slot, `target/slot-1` to `slot-3` of the main checkout, and holds it until cargo ends. It prefers the
   slot this worktree used last, then one that rested for half an hour. When all are taken it waits;
2. when another worktree used the slot last, gives every file of this worktree a new date, so cargo builds the
   repo's own crates again. The outside libraries (most of the work) stay built;
3. turns on the features the whole app uses for the crates named with -p, as Fork CI does. `--no-default-features`
   and `--all-features` switch that off;
4. on a Mac, leaves out the tests known to fail there (fork/known_failures_mac.py) and says how many;
5. runs at low priority, with 4 compile jobs (CARGO_BUILD_JOBS overrides). The full check, `xtask ci`, has the Mac's
   number of jobs, and is stopped after FULL_CHECK_MINUTES.

A program it built lies in the slot, and the next agent may replace it: start it with `fork/cargo.sh run`.
Tests: `python3 -I fork/test_build_slot.py`.
"""

import fcntl
import os
import platform
import re
import signal
import subprocess
import sys
import time
from pathlib import Path

SLOTS = 3
JOBS = "4"
# The longest of the 25 full checks that ended by themselves took 55 minutes, on a busy Mac; most took 10 to 25. A third
# on top is room for a worse day. A check that needs more hangs, or shares the Mac with too much.
FULL_CHECK_MINUTES = 75
RESTED = 1800  # seconds: a slot unused for so long goes to another worktree before an empty slot is filled
NOTE = ".last-worktree"
HELD = "FORK_BUILD_SLOT"  # set for cargo and what it starts, so a nested call uses the slot it is in
WITH_FEATURES = {"test", "t", "build", "b", "check", "c", "clippy", "run", "r", "bench", "nextest"}


def git(root, *args):
    out = subprocess.run(["git", "-C", str(root), *args], capture_output=True, check=False)
    if out.returncode != 0:
        sys.exit(f"fork/cargo.sh: git {args[0]}: {out.stderr.decode().strip()}")
    return out.stdout


def say(text):
    print(f"fork/cargo.sh: {text}", file=sys.stderr, flush=True)


def identity(root):
    """This worktree: its path, and the folder's own number, so one made again at the same path counts as another."""
    return f"{root}\n{os.stat(root).st_ino}\n"


def read_note(slot):
    try:
        return (slot / NOTE).read_text(encoding="utf-8")
    except OSError:
        return ""


def slot_order(folder, me):
    """This worktree's last slot, then a rested one (its libraries are built), then an empty one, then the oldest."""

    def key(slot):
        note = read_note(slot)
        if not note:
            return (2, 0, slot.name)
        used = (slot / NOTE).stat().st_mtime
        return (0 if note == me else 1 if time.time() - used > RESTED else 3, used, slot.name)

    return sorted((folder / f"slot-{n}" for n in range(1, SLOTS + 1)), key=key)


def take_slot(folder, me):
    """A slot and its open lock. Cargo inherits the lock (`run`), so a slot stays taken when only this script is killed."""
    waited = False
    while True:
        for slot in slot_order(folder, me):
            slot.mkdir(parents=True, exist_ok=True)
            lock = open(folder / f"{slot.name}.lock", "a+", encoding="utf-8")
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return slot, lock
            except BlockingIOError:
                lock.close()
        if not waited:
            say(f"all {SLOTS} build slots are taken; waiting for one")
            waited = True
        time.sleep(2)


def refresh(root, slot, me):
    """Makes cargo build this worktree's code when the slot holds another's."""
    note = slot / NOTE
    last = read_note(slot)
    if last == me:
        os.utime(note)
        return
    note.unlink(missing_ok=True)  # stopped halfway, the next call starts over
    files = git(root, "ls-files", "-z", "--cached", "--others", "--exclude-standard").split(b"\0")
    for name in files:
        path = os.path.join(os.fsencode(root), name)
        if name and os.path.isfile(path) and not os.path.islink(path):
            os.utime(path)
    note.write_text(me, encoding="utf-8")
    if last:
        say(f"{slot.name} held another worktree's code: this repo's crates are built again")


def packages(args):
    found = []
    for i, a in enumerate(args):
        if a in ("-p", "--package") and i + 1 < len(args):
            found.append(args[i + 1])
        elif a.startswith("--package="):
            found.append(a.partition("=")[2])
        elif re.fullmatch(r"-p[\w-]+", a):
            found.append(a[2:])
    return found


def with_features(root, args):
    """`args` plus the features the whole app turns on for the named crates."""
    own = args[: args.index("--")] if "--" in args else args
    command = next((a for a in own if not a.startswith(("-", "+"))), "")
    names = packages(own)
    if command not in WITH_FEATURES or not names or {"--no-default-features", "--all-features"} & set(own):
        return args
    out = subprocess.run(
        [sys.executable, "-I", str(root / "fork/affected.py"), "--features-of", *names],
        capture_output=True, text=True, check=False,
    )
    if out.returncode != 0:
        sys.exit(f"fork/cargo.sh: the features of {' '.join(names)}: {out.stderr.strip()}")
    features = out.stdout.strip()
    return [*own, "--features", features, *args[len(own):]] if features else args


def leave_out_known_failures(root, env):
    """Makes the list of known failures cargo's test runner, and refuses a list that grew."""
    script = root / "fork/known_failures_mac.py"
    if sys.platform != "darwin" or not script.exists():
        return
    if (check := subprocess.run([sys.executable, "-I", str(script), "--check"], check=False)).returncode:
        sys.exit(check.returncode)
    machine = {"arm64": "AARCH64"}.get(platform.machine(), "X86_64")
    env[f"CARGO_TARGET_{machine}_APPLE_DARWIN_RUNNER"] = f"python3 -I {script}"


def folder_of(args):
    """Where cargo looks for the repo: beside `--manifest-path`, else the current folder."""
    for i, a in enumerate(args):
        if a == "--manifest-path" and i + 1 < len(args):
            return Path(args[i + 1]).resolve().parent
        if a.startswith("--manifest-path="):
            return Path(a.partition("=")[2]).resolve().parent
    return Path(".")


def run(cmd, env, *keep, minutes=None):
    """Runs cargo and returns its exit code. A stop signal, or the end of `minutes`, stops cargo and all it started."""
    child = subprocess.Popen(
        cmd, env=env, preexec_fn=lambda: os.nice(10), pass_fds=[f.fileno() for f in keep], start_new_session=True
    )
    for s in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(s, lambda n, _frame: os.killpg(child.pid, n))
    try:
        code = child.wait(minutes and minutes * 60)
    except subprocess.TimeoutExpired:
        os.killpg(child.pid, signal.SIGKILL)
        child.wait()
        say(f"stopped after {minutes:g} minutes, the limit of the full check; it has no result")
        return 124
    return 128 - code if code < 0 else code


def main(args):
    if not args:
        sys.exit("usage: fork/cargo.sh <cargo arguments>, for example: fork/cargo.sh test -p <crate> --lib <filter>")
    root = Path(git(folder_of(args), "rev-parse", "--show-toplevel").decode().strip()).resolve()
    env = dict(os.environ)
    leave_out_known_failures(root, env)
    if env.get(HELD) and env.get("CARGO_TARGET_DIR") == env[HELD]:
        return run(["cargo", *with_features(root, args)], env)
    common = git(root, "rev-parse", "--path-format=absolute", "--git-common-dir").decode().strip()
    me = identity(root)
    slot, lock = take_slot(Path(common).parent / "target", me)
    with lock:
        refresh(root, slot, me)
        env[HELD] = env["CARGO_TARGET_DIR"] = str(slot)
        full = args[:2] == ["xtask", "ci"]
        if not full:
            env.setdefault("CARGO_BUILD_JOBS", JOBS)
        code = run(["cargo", *with_features(root, args)], env, lock, minutes=FULL_CHECK_MINUTES if full else None)
        fcntl.flock(lock, fcntl.LOCK_UN)  # also for a program cargo left running
        return code


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
