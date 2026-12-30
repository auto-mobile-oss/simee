#!/usr/bin/env bash
# Tests for build-times.sh with no build and no load: its option parsing, and the change-and-restore
# of the files its incremental builds touch (--dry-run changes each, checks it came back
# byte for byte with its old modification time). A file is put back when the run fails with it
# changed too. The tests use copies in a temporary directory, never the checkout's own files.
#
#   scripts/bench/test-build-times.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-build-times.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
mtime() { stat -c %Y "$1" 2>/dev/null || stat -f %m "$1"; }
printf 'fn main() {}\n' >"$work/leaf.rs"
printf 'pub fn x() {}' >"$work/core.rs" # no trailing newline
touch -t 202001010000 "$work/leaf.rs" "$work/core.rs"
sum_before=$(cksum "$work/leaf.rs" "$work/core.rs")
t_leaf=$(mtime "$work/leaf.rs")
t_core=$(mtime "$work/core.rs")
export BUILD_TIMES_LEAF_FILE=$work/leaf.rs BUILD_TIMES_CORE_FILE=$work/core.rs

out=$("$here/build-times.sh" --help 2>&1)
rc=$?
check "--help exits 0 and names the incremental builds" "$([ "$rc" = 0 ] && grep -q 'leaf' <<<"$out" && grep -q 'check' <<<"$out" && echo ok)"

out=$("$here/build-times.sh" --only "workspace nope" --dry-run 2>&1)
rc=$?
check "an unknown build is refused (2)" "$([ "$rc" = 2 ] && grep -q 'unknown build nope' <<<"$out" && echo ok)"

out=$("$here/build-times.sh" --bogus 2>&1)
rc=$?
check "an unknown option is refused (2)" "$([ "$rc" = 2 ] && echo ok)"

# Without the fixture overrides: every file the incremental builds change must exist in this tree
# (#4027). Run in a copy of those files and scripts/bench, so the checkout's sources are never edited.
repo=$(cd "$here/../.." && pwd)
copy=$work/copy
mkdir -p "$copy/scripts"
cp -R "$repo/scripts/bench" "$copy/scripts/bench"
for f in apps/simee/src/main.rs crates/sim-core/src/lib.rs crates/sim-a11y/src/wire.rs crates/sim-body/src/lib.rs crates/sim-recording/src/lib.rs crates/sim-prototype/src/lib.rs crates/sim-core/src/form_factor.rs; do
  mkdir -p "$copy/$(dirname "$f")"
  [ -f "$repo/$f" ] && cp "$repo/$f" "$copy/$f"
done
out=$(env -u BUILD_TIMES_LEAF_FILE -u BUILD_TIMES_CORE_FILE "$copy/scripts/bench/build-times.sh" --dry-run 2>&1)
rc=$?
check "--dry-run on the tree's own files exits 0" "$([ "$rc" = 0 ] && grep -q 'sim-a11y/src/wire.rs changed and restored' <<<"$out" && echo ok)"
[ "$rc" = 0 ] || echo "$out" | tail -3

out=$("$here/build-times.sh" --dry-run --rounds 5 --only "leaf core" 2>&1)
rc=$?
check "--dry-run succeeds without a gate or a build" "$([ "$rc" = 0 ] && grep -q 'leaf.rs changed and restored' <<<"$out" && grep -q 'core.rs changed and restored' <<<"$out" && echo ok)"
check "--dry-run's plan names the builds and rounds" "$(grep -q 'builds \[leaf core\], 5 round' <<<"$out" && echo ok)"
check "--dry-run leaves both files byte for byte" "$([ "$(cksum "$work/leaf.rs" "$work/core.rs")" = "$sum_before" ] && echo ok)"
check "--dry-run leaves their modification times" "$([ "$(mtime "$work/leaf.rs")" = "$t_leaf" ] && [ "$(mtime "$work/core.rs")" = "$t_core" ] && echo ok)"

out=$(BUILD_TIMES_DRY_FAIL=1 "$here/build-times.sh" --dry-run 2>&1)
rc=$?
check "a run that fails with a file changed exits 1" "$([ "$rc" = 1 ] && echo ok)"
check "...and puts the file back (trap)" "$([ "$(cksum "$work/leaf.rs" "$work/core.rs")" = "$sum_before" ] && [ "$(mtime "$work/leaf.rs")" = "$t_leaf" ] && echo ok)"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
