#!/bin/sh
# Make mergiraf the merge driver of this clone for Rust, TOML and JSON files: it merges by the code's structure, so two
# additions at the same spot do not clash. It writes only this clone's git config and .git/info/attributes (every
# worktree of the clone shares both), so no official file changes. Safe to run twice; run it again after moving
# mergiraf. Without mergiraf it changes nothing and git's own merge is used.
#
#   sh fork/merge-tool.sh         set it up
#   sh fork/merge-tool.sh --off   take it out again
#   MERGIRAF=/path/to/mergiraf    use this one instead of the one on PATH or Homebrew's
set -eu

attributes="$(git rev-parse --git-path info/attributes)"
begin="# BEGIN fork merge driver (fork/merge-tool.sh)"
end="# END fork merge driver"

# the attributes file without our block
others() {
  [ -f "$attributes" ] || return 0
  awk -v b="$begin" -v e="$end" '$0 == b {skip = 1} !skip {print} $0 == e {skip = 0}' "$attributes"
}

write() {
  mkdir -p "$(dirname "$attributes")"
  new="$attributes.new.$$"
  cat > "$new"
  /bin/mv -f "$new" "$attributes"
}

if [ "${1:-}" = "--off" ]; then
  rest="$(others)"
  printf '%s' "${rest:+$rest
}" | write
  git config --remove-section merge.mergiraf 2>/dev/null || true
  echo "merge-tool: off; git's own merge is used"
  exit 0
fi
[ $# -eq 0 ] || { echo "merge-tool: unknown argument $1" >&2; exit 2; }

tool="${MERGIRAF:-$(command -v mergiraf || true)}"
if [ -z "$tool" ]; then
  for dir in /opt/homebrew/bin /usr/local/bin; do
    if [ -x "$dir/mergiraf" ]; then tool="$dir/mergiraf"; break; fi
  done
fi
if [ -z "$tool" ] || ! "$tool" --version >/dev/null 2>&1; then
  if command -v brew >/dev/null 2>&1 || [ -x /opt/homebrew/bin/brew ]; then
    echo "merge-tool: mergiraf is not installed (brew install mergiraf); git's own merge is used"
  else
    echo "merge-tool: neither mergiraf nor Homebrew is installed; git's own merge is used"
  fi
  exit 0
fi

# git puts file names and quoted labels in for the % words. mergiraf answers 0 (merged) or 1 (clashes, marked in the
# file). Anything else, or a 1 without a marker, would leave official's side out unseen, so git's own merge does that
# file then; the same when mergiraf is gone later.
driver="t=%A.mergiraf; r=2
if [ -x '$tool' ]; then '$tool' merge %O %A %B -o \"\$t\" -s %S -x %X -y %Y -p %P -l %L -t 30000 2>/dev/null && r=0 || r=\$?; fi
if [ -s \"\$t\" ] && { [ \$r = 0 ] || { [ \$r = 1 ] && grep -q '^<<<<<<<' \"\$t\"; }; }; then cat \"\$t\" > %A; rm -f \"\$t\"; exit \$r; fi
rm -f \"\$t\"; git merge-file --diff3 --marker-size=%L -L %X -L %S -L %Y %A %O %B"
git config merge.mergiraf.name "mergiraf, a merge by the code's structure"
git config merge.mergiraf.driver "$driver"
{
  others
  echo "$begin"
  for kind in rs toml json; do echo "*.$kind merge=mergiraf"; done
  echo "$end"
} | write
echo "merge-tool: $("$tool" --version) merges .rs, .toml and .json files in this clone"
