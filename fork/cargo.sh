#!/bin/sh
# The one way agents build and test on a Mac: `fork/cargo.sh <cargo arguments>` in place of `cargo <arguments>`.
#   fork/cargo.sh test -p <crate> --lib <filter>
# It takes a build folder that worktrees share, and makes sure the code tested is this worktree's own.
# How: fork/build_slot.py.
exec python3 -I "$(dirname "$0")/build_slot.py" "$@"
