# craft-libs: the fork's copy

List: craft-libs comes from `techneissa/craft-libs`, official's commit plus the fork's render changes, swapped in by one `[patch]` block at the end of `Cargo.toml`.

## What it does

Official LightCraft takes every craft-libs crate at one commit of `storytold/craft-libs`. The fork needs two changes in there:

- `craft-develop`: the fork's slider strength, Noise Reduction Contrast and macOS Colour white balance ([slider-strength.md](slider-strength.md)).
- `craft-raw`: the zero-marker repair of Panasonic raw format 2.

They are commits on top of official's commit, on a branch of `techneissa/craft-libs` named after it: `lightcraft/fork-render-on-<official commit>`.

The dependency lines in `Cargo.toml` stay exactly as official writes them. The block between `BEGIN fork craft-libs` and `END fork craft-libs` at the end of the file sends all of them to the fork's branch, so an official bump no longer clashes (until 2026-12-22 the fork rewrote about 40 lines, and every bump clashed on them).

## When official moves its craft-libs commit

1. In `$WORKSPACE/repos/craft-libs`: `git fetch storytold && git switch -c lightcraft/fork-render-on-<new> <new>`, then cherry-pick the fork's commits from the previous branch.
2. `cargo test -p craft-develop -p craft-raw`. A clean cherry-pick can still fail to compile: official tests call functions the fork gave other parameters.
3. `git push origin lightcraft/fork-render-on-<new>`.
4. In LightCraft: `python3 -I fork/upstream.py start` finds that branch by its name, writes the block and refreshes `Cargo.lock` ([merging.md](merging.md)). For a new commit on the same branch, by hand: `python3 -I fork/craft-libs-patch.py <head of that branch>`, then `cargo metadata --format-version 1 >/dev/null`. The lock must name one craft-libs source only.

## Own files

`fork/craft-libs-patch.py`

## Hooks in official files

`Cargo.toml` (the block at its end), `Cargo.lock`
