# Known failures

### Tests that always fail on a Mac

`fork/known-failures-mac.txt` lists them: `<package> <test path>` on a line, with why above it. `fork/cargo.sh test` leaves
them out and says how many, so a red test there is a new failure and nobody has to prove that it is not theirs
([known_failures_mac.py](known_failures_mac.py)). To see whether one passes now, name it in full:
`fork/cargo.sh test -p <package> --lib -- --exact <test path>`.

The list only shrinks. `fork/cargo.sh` refuses to test, and Fork CI fails, when a line was added: a test that starts to fail
is fixed. When a listed test passes, its line goes. A test that fails only now and then is no case for the list: it gets an
issue.

### Accepted failures that Fork CI skips

`fork/known-failures.txt` is the list Fork CI skips (one test path per line, `#` for a comment); it is read by
`fork/skip-known-failures.sh`, cargo's test runner on Linux (`.cargo/config.toml`), which passes each line to the test
binaries as `--skip`. A line skips every test whose path contains it, so write the full path. A red Fork CI run
therefore means a failure nobody accepted. Add a line here and to the `.txt` only when techneissa accepts a failure;
delete both when the test is fixed. A test file is never edited to hide a failure.

None at the moment (`fork/known-failures.txt` holds no test).

### Known failures on Fork CI only (Linux)

None other. `tests::macos_colour` (`crates/engine`) runs on macOS only (`#[cfg(target_os = "macos")]` in `tests.rs`,
techneissa 2026-11-01): it failed on Linux and stopped `cargo test` before the later crates (ui-egui, apps) ran.
