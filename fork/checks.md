# Checks for a fork feature

`AGENTS.md` (Working on the fork) has the rule: the touched tests and clippy after each change, `cargo fmt --all --check`,
and the full check once per batch, on `custom` before the push. This page says why and how.

- A pull request to `custom` starts no run on GitHub. The push of the batch does: Fork CI tests the whole workspace on ten
  machines ([github-builds.md](github-builds.md)). Read its result (`gh run list -R techneissa/lightcraft -w "Fork CI" -b
  custom`) and fix a failure in the next round.
- The official CI runs on Linux, so macOS-only tests (`macraw`, macOS Colour) run only on the Mac. A failure Fork CI shows
  only on Linux is noted, not fixed (Mac only, in FORK.md).
- **The full check's limit is 75 minutes** (`FULL_CHECK_MINUTES` in [build_slot.py](build_slot.py)). The longest of the 25
  that ended by themselves took 55, on a busy Mac; most took 10 to 25. Exit code 124 means it was stopped: look at the end
  of its log for what it hung on before you start it again.

## Small looks fixes skip the pull request (techneissa, 2026-11-02)

A fix that only changes how something looks (alignment, spacing, size, an icon's drawing, a label, a hover text, a
colour) and changes no behaviour, saved data or command goes straight onto `custom` as its own commit, with no pull
request. Run the touched tests, clippy on the touched crate and `cargo fmt
--all --check` first. Fork CI checks `custom` after the push; a failure there is fixed in the next round. Several such
fixes in one round go in together. Anything that changes behaviour, data or a command still goes through a pull
request. A lane never pushes to `custom` itself: it commits the fix locally and the orchestrator puts it
on `custom`.

## Faster builds on this Mac

- **One way to build: `fork/cargo.sh`.** `fork/cargo.sh test -p <crate> --lib <filter>` in place of `cargo test …`; the
  same for `clippy`, `check`, `build`, `run` and `xtask`. It takes one of three build folders (`target/slot-1` to
  `slot-3` of the main checkout), holds it until cargo ends, and waits when all are taken. The outside libraries stay
  built from task to task. When another worktree used the folder last, it has this repo's own crates built again, so a
  test never runs another worktree's code. It adds the features the whole app uses (`lightcraft-engine/sam` and others),
  which a plain `cargo test -p` leaves out. Nobody gives out slots, sets `CARGO_TARGET_DIR` or touches sources by hand.
  Start a program it built with `fork/cargo.sh run`: the file in the slot may be replaced by the next task's.
  How: [build_slot.py](build_slot.py); its test: `python3 -I fork/test_build_slot.py`.
- **No sccache.** Tried and removed on 2026-11-02: a build in another target folder never hits the cache (0 of 49
  hits), and a cold cache made a build slower (46 s against 36 s for `lightcraft-pipeline`).
- **Load is the biggest cost.** The same clean build takes about 6 min when little else runs and 22 min when much does.
  `fork/cargo.sh` builds at low priority with 4 jobs, and three builds at most run at once.
- **Build only when it buys something** (techneissa, 2026-11-02): logic tests, AI model runs, and the round's pictures (one build at the end of a round, not after each change). Never rebuild just to see that a button or label is there. Small UI-only changes (a button, a label, hover text, a spacing nudge) are pushed without a local build or test run; Fork CI checks them.
- **Batch the Mac's work.** After a single merge nothing builds or tests on the Mac. Once per batch of merges:
  `fork/sync-docs.py`, the full check, one push.
- **Driving the app** (control channel, screenshots): always with a scratch library (`--library <scratch folder>`) and its own `LIGHTCRAFT_CONFIG_DIR`; without `--library` the app opens the real library (2026-11-02: a lane imported a test photo into it and had to remove it).
- **PR and issue body files** are named after the repo and branch (`$TMPDIR/lightcraft-<branch>-body.md`), never a
  shared `$TMPDIR/body.md`: every session on this Mac uses the same `$TMPDIR`.
