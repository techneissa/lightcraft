# GitHub builds the app

The workflow `.github/workflows/fork-build.yml` (Actions ▸ Fork build) builds on every push to `custom`, and runs by
hand. Nothing merges the official update on a schedule: it is merged only when techneissa asks. A hand run with the box
**merge** ticked first merges it into `custom` the same way the script does; a push never merges. Then it builds the Mac app, and
publishes it as the release [`custom-build`](https://github.com/techneissa/lightcraft/releases/tag/custom-build)
(its notes name the commit). The update script downloads it ([update.md](update.md)). A merge that clashes is left out: the run builds
`custom` as it is and warns. The run pushes its merge with the secret `FORK_PUSH_TOKEN`, the
fine-grained token "BuildCraft forks" (the LightCraft, PdfCraft and SolidCraft forks; Contents and Workflows:
read and write): GitHub's own token may not push an official update that changes a workflow file. Without the
secret it uses GitHub's own token.

## Fork CI and `fork-gate`

The workflow `.github/workflows/fork-ci.yml` (Actions ▸ Fork CI) is the check on GitHub, so the full suite never runs
on this Mac. It calls techneissa's copy of the shared gate, `techneissa/craft-common-actions` (storytold's plus an `sccache`
input, on here, that also caches the workspace crates' compiled code; merged from storytold weekly, see FORK.md there). One workflow for both events, through the suite's shared gate workflow (the same Ubuntu packages,
craft-fonts commit, Rust install and cache as `ci.yml`; it reads the packages and the commit from `ci.yml`), running
`fork/ci.sh` as ten jobs at once (`gate (1)` to `gate (10)`):

- **A pull request to `custom`** no longer starts Fork CI (techneissa, 2026-11-03: a batch of PRs is merged and tested once); run by hand on a branch, it tests what it can break. `fork/affected.py` lists the crates with a changed file
  plus every workspace crate that depends on one (`cargo metadata`; normal, dev and build dependencies).
  `Cargo.toml`, `Cargo.lock`, `.cargo/`, `.config/`, `.github/`, `xtask/`, `clippy.toml`, `rustfmt.toml`,
  `fork/known-failures.txt`, `fork/skip-known-failures.sh`, `fork/ci.sh`, `fork/affected.py` or any file outside the
  crates that is not Markdown (it may be a build input) tests every crate. Exceptions: a file a crate compiles in
  counts for that crate (`EMBEDDED`, copied from `xtask/src/ci_quick.rs`, whose test keeps it complete), and
  `fork/tests.d/` is no build input. A change to notes only (Markdown outside the crates) runs the format check and
  nothing else.
- **A push to `custom`** (a merged official update included) tests everything: the steps of `cargo xtask ci`
  (format, clippy, the `heif` feature, tests and doc tests, parity, layers, assets, wasm) except the GPU hardware
  run, which needs an adapter the runners lack.
- **The ten jobs** each run `cargo test -p …` for a group of crates, balanced by an estimated time per crate
  (seconds on a runner: its tests plus its lines of Rust over 200, times 0.1; `WEIGHT_OVERRIDES`, `ONEOFF_WEIGHT` and
  `HEIF_WEIGHT` in `fork/affected.py` hold measured values). `lightcraft-ui-egui`'s tests take 24 to 41 minutes on one
  machine (about 2800 lib tests), so they are split over the last six jobs (`SHARDS`), one shard each and nothing
  else: each runs every sixth test of each of the crate's test binaries, by exact name (`FORK_TEST_SHARD`, read by
  `fork/skip-known-failures.sh`), and the first also runs its doc tests. Group 1 runs the one-off steps, the engine has
  group 2, and the other crates share groups 3 and 4. Every shard compiles the crate's test binary (5 to 6 minutes):
  the shared gate caches dependencies and the workspace libraries, but no test binary.
- **The split needs the runner to recognise a test binary** by where cargo puts it. Rust 1.100 moved test binaries to
  `target/debug/build/<crate>/<hash>/out/`, and until 2026-11-26 every shard ran the whole crate, which made Fork CI
  38 to 50 minutes (#386). A group with a shard now fails (step `sharded`) when the runner split nothing, and
  `python3 -I fork/coverage.py` shows that a change to the split still tests everything once.
  The number of jobs is `GROUPS` in `fork/affected.py` and the matrix in `fork-ci.yml`; a test keeps them equal.
  Group 1 also runs the one-off steps: `fork/official-files.py --check` ([merging.md](merging.md)), format, clippy `-D warnings --all-targets` on the tested
  crates, `cargo xtask layers` and `assets`, `parity` when the tracker docs, a command or control crate
  (`lightcraft-engine`, `-develop`, `-ui-egui`, `-cli`) or a deleted or renamed file is in the change, `wasm` when a
  tested crate is in the web build. Every test run passes the features the whole workspace turns on (for example
  `lightcraft-engine/sam`, from the desktop app): `cargo test -p …` alone builds fewer and fails the tests that need
  them. It is `cargo test`, not nextest: the demo scenes are cached per process and nextest generates them again for
  every test (`ci.yml` notes it is much slower here). Each job writes its time to the run's summary.
- **`fork-gate`** is the last job and passes only when every job passed. Its name is what a pull request waits
  for. A failing test or clippy warning in a tested crate fails it.
- The accepted failures in `known-failures.txt` ([known-failures.md](known-failures.md)) are skipped by cargo's test
  runner on Linux (`.cargo/config.toml`), so a red run is a new failure.

On this Mac: `git diff --name-only mine/custom | python3 -I fork/affected.py --summary` shows the plan,
`sh fork/ci.sh --part 1/10 --print` the commands, `python3 fork/test_affected.py` the script's tests,
`python3 -I fork/coverage.py` the comparison with `mine/custom`. Nothing else of
`fork/ci.sh` runs here. A run by hand (Actions ▸ Fork CI ▸ Run workflow) on `custom` also saves the dependency cache
that pull requests then restore; other runs only read it.

### The official `CI` workflow is switched off

The official `CI` workflow (`ci.yml`, one machine, the whole suite, 35 to 55 minutes) is disabled in the repo's
Actions settings, not by a file edit, so `ci.yml` stays as the official project has it and an official update never
clashes on it. It would run a second full check on every pull request and push.

- Turn it off: `gh workflow disable CI -R techneissa/lightcraft` (Actions ▸ CI ▸ ⋯ ▸ Disable workflow).
- Turn it back on: `gh workflow enable CI -R techneissa/lightcraft`.
- Fork CI reads two values from `ci.yml` (the Ubuntu packages and the craft-fonts commit), so it keeps working while
  `CI` is disabled; it fails with a message when `ci.yml` no longer has them.

The official update is merged only when techneissa asks, by the steps in [merging.md](merging.md).
The issue [What waits upstream](https://github.com/techneissa/lightcraft/issues/585) says what waits (below).
`~/scripts/craft/sync-common-actions.sh` keeps techneissa/craft-common-actions level with the official one.

The official project's own workflows (CI, CI (Windows), Windows ARM64, FreeBSD, Nix, Packaging lint, SonarCloud, Release with its nightly dry run) are
switched off in this fork, which only ships the Mac app;
the official project runs them. A workflow the official project adds later starts switched on; switch it off
in Actions unless it is wanted here.

## No Mac was free

GitHub gives a build up when it finds no Mac within 15 minutes; the run then fails without a single step. The workflow
`.github/workflows/fork-build-again.yml` (Actions ▸ Fork build again) starts such a run again after ten minutes, at most four
times, and only while it builds the newest commit of `custom` ([no-mac.py](no-mac.py)). It waits on a Linux machine. After
that the run stays red: start it by hand (Actions ▸ Fork build ▸ Re-run). A build that had a Mac and failed is not started
again: read its log.

## What waits upstream

The workflow `.github/workflows/upstream-watch.yml` (Actions ▸ Upstream watch) runs once a day, and by hand. It writes the
issue **What waits upstream**: how many official changes wait, which known trouble spots they touch
(`fork/upstream-watch.json` lists them), which files would clash, which fork features those files belong to, and what looks
worth having. When neither side changed, it writes nothing. It never merges and pushes nothing: its token may only read the
code and write issues. It runs on a Linux machine. The page: `python3 -I fork/upstream-watch.py mine/custom origin/main`.
