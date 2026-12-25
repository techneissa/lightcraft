#!/usr/bin/env python3
"""Tests of fork/build_slot.py with a tiny repo of its own: `python3 -I fork/test_build_slot.py` (a few seconds)."""

import fcntl
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
LIB = """
pub fn code() -> &'static str { "NAME" }
#[test]
fn says() { println!("code={} note={} at={}", code(), include_str!(concat!(env!("OUT_DIR"), "/note")), env!("CARGO_MANIFEST_DIR")); }
"""
# reads a file outside the crate, as the apps' build scripts do
BUILD = """
fn main() {
    println!("cargo:rerun-if-changed=../note.txt");
    let out = std::env::var("OUT_DIR").unwrap();
    std::fs::copy("../note.txt", format!("{out}/note")).unwrap();
}
"""


def sh(cwd, *cmd, **env):
    keep = {k: v for k, v in os.environ.items() if k not in ("CARGO_TARGET_DIR", "FORK_BUILD_SLOT")}
    out = subprocess.run(cmd, cwd=cwd, env=keep | env, capture_output=True, text=True, check=False)
    if out.returncode != 0:
        raise AssertionError(f"{cmd}: {out.stdout}{out.stderr}")
    return out.stdout


class SharedBuildFolder(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp()).resolve()
        self.addCleanup(shutil.rmtree, self.tmp)
        main = self.main = self.tmp / "main"
        (main / "one/src").mkdir(parents=True)
        (main / "fork").mkdir()
        for name in ("cargo.sh", "build_slot.py"):
            shutil.copy(HERE / name, main / "fork")
        (main / "fork/affected.py").write_text("")  # no crate has extra features here
        (main / ".gitignore").write_text("/target\nCargo.lock\n")
        (main / "Cargo.toml").write_text('[workspace]\nmembers = ["one"]\nresolver = "2"\n')
        (main / "one/Cargo.toml").write_text('[package]\nname = "one"\nversion = "0.1.0"\nedition = "2021"\n')
        (main / "one/build.rs").write_text(BUILD)
        self.write(main, "main")
        sh(main, "git", "init", "-q", "-b", "main")
        sh(main, "git", "add", "-A")
        sh(main, "git", "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "one")
        self.a, self.b = self.tmp / "a", self.tmp / "b"
        for tree in (self.a, self.b):
            sh(main, "git", "worktree", "add", "-q", "--detach", str(tree))
            self.write(tree, tree.name)
        # both worktrees must share slot-1
        for n in (2, 3):
            (main / "target").mkdir(exist_ok=True)
            lock = open(main / f"target/slot-{n}.lock", "w")
            self.addCleanup(lock.close)
            fcntl.flock(lock, fcntl.LOCK_EX)

    def write(self, tree, name):
        (tree / "one/src/lib.rs").write_text(LIB.replace("NAME", name))
        (tree / "note.txt").write_text(name)

    def says(self, tree):
        out = sh(tree, "fork/cargo.sh", "test", "-q", "--offline", "-p", "one", "--lib", "--", "--nocapture")
        return next(line for line in out.splitlines() if line.startswith("code="))

    def test_each_worktree_gets_its_own_result(self):
        want = {t: f"code={t.name} note={t.name} at={t}/one" for t in (self.a, self.b)}
        for tree in (self.a, self.b, self.a, self.a, self.b):
            self.assertEqual(self.says(tree), want[tree])
        # an edit in the worktree that has the slot
        (self.b / "note.txt").write_text("new")
        self.assertEqual(self.says(self.b), want[self.b].replace("note=b", "note=new"))


if __name__ == "__main__":
    unittest.main()
