# Merging

## An official update

In the app's repo, on `custom` with nothing uncommitted. Each step prints what it did; none pushes.

1. `python3 -I fork/upstream.py start`: a new branch `merge/upstream-<date>` with official's `main` merged in. mergiraf
   (`brew install mergiraf`; set up by [merge-tool.sh](merge-tool.sh)) merges Rust, TOML and JSON by their structure. The
   dependency lines become official's plus the fork's own, the craft-libs block is written again, `Cargo.lock` is
   official's, refreshed. It stops before it changes anything when official moved craft-libs and the fork has no branch
   there yet ([craft-libs.md](craft-libs.md)).
2. Few clashes: settle them, commit. Many: `python3 -I fork/upstream.py lanes 5` splits them into five lists and writes
   `fork/merge-brief.md` from [merge-lanes.md](merge-lanes.md); one agent per lane, each on a branch from that commit, then
   merge the lanes back. The settled choices are in [merge-decisions.md](merge-decisions.md). A clash left in a
   `Cargo.toml`: fix it, then `python3 -I fork/upstream.py settle`.
3. `python3 -I fork/upstream.py check`: markers, lost tests, the lock's craft-libs source, what official changed in the
   files the fork keeps its own copy of ([own-copies.txt](own-copies.txt)) and in tracker rows it has its own version of.
4. Build and test (the full check, `fork/cargo.sh xtask ci --quick`, [checks.md](checks.md)), then `python3 -I fork/upstream.py finish`: one merge commit in place of all the
   work in between, with the same files.
5. `git switch custom && git merge --ff-only merge/upstream-<date>`, then push.

What keeps an update quiet is that the fork adds files and leaves official's alone:

| The fork's | is in | read |
|---|---|---|
| translations | `crates/ui-egui/locales/fork/` | after official's language files; the fork's wins |
| What's New entries | [whats-new.md](whats-new.md) | before official's in Help ▸ What's New |
| tracker rows | [parity-checklist.md](parity-checklist.md) | over official's by `cargo xtask parity` |
| craft-libs commit | the block at the end of `Cargo.toml` | [craft-libs.md](craft-libs.md) |

`fork/official-files.py --check` (Fork CI, and `upstream.py check`) fails when official's language files or the two notes
files differ from official's, or when a new `mod` line or list entry of the fork stands in an official file. The older
cases are in [official-files.txt](official-files.txt), which only shrinks. A translation the fork lacks is left out, never
filled with the English text: English shows by itself.

The fork's own functions, types and tests sit in a child module of the official file they belong to, behind one
`mod fork;`: `render.rs` has `render/fork.rs` (or `render/fork/<topic>.rs`). A hook a note places in `foo.rs` is there or in
`foo/fork…`; `git grep <name>` finds it. The names come back into the official file as a list (`use fork::{…}`), never as
`fork::*`: a name official adds later then stops the build instead of hiding ours. Three crates' `lib.rs` list the names
too, so a new module there takes its `mod` line in `fork.rs` and its name in that list.

## Feature branches without clashes

Two branches that each add a feature touch no common file, so GitHub's merge button never reports a conflict
between them (techneissa, 2026-11-01: five branches in one evening made each other conflict about six times, always
in the same shared notes).

| What used to be shared | Now |
|---|---|
| the feature list in `FORK.md` | one `List:` line in the feature's own `fork/<slug>.md`; `fork/features.sh` prints every line; the older ones are in `fork/features.md`, which new features never edit |
| long `run cargo test …` lines in `fork/tests.sh` | `fork/tests.d/<slug>.txt`, one file per feature; `tests.sh` loops over them |
| the feature's What's New entry | `## What's New entry` in `fork/<slug>.md`; `fork/sync-docs.py` copies it into `fork/whats-new.md` after the merge |
| the feature's tracker rows | `## Parity rows` in `fork/<slug>.md`, copied the same way into `fork/parity-checklist.md`; a row with an official id replaces official's |
| the parity summary table (`cargo xtask parity --write`) | not committed in a feature branch; `fork/sync-docs.py` refreshes it after the merge. A stale summary only prints a note in `cargo xtask parity`, never fails it |
| `docs/gaps.md` | not edited in a feature branch, except one existing row changed in place |

The sync is one commit on `custom` by whoever merges (`python3 fork/sync-docs.py`, then `docs: sync fork notes`). It is
safe to run twice.

### Why separate files and not `merge=union`

A `.gitattributes` line `merge=union` keeps both sides of a clash in git on this Mac, but GitHub's merge button and its
"This branch has conflicts" check ignore `.gitattributes` merge settings (reported by GitHub support, and still so in the
February 2021 test in the keep-a-changelog thread; nothing newer found 2026-11-02). Branches that only clash on
GitHub would stay blocked, so the fix is that they never touch the same lines. `merge=union` would also keep both
copies of a line that both sides changed. It is not used.

### If two branches still clash

- Merge `mine/custom` into your branch (`git merge mine/custom`), fix, push. Git remembers the fix (`rerere`).
- In a feature branch, the clash is in a file you were told not to edit: undo your edit to it and move the text into
  your `fork/<slug>.md` as above.
- A clash in official code is a real one: both hooks are kept, as before.
