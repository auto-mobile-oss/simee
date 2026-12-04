#!/usr/bin/env bash
# Tests for record.sh with no device, no build and no gate: --dry-run prints every arm and
# activity and exits before any of them, and bad input is refused with status 2.
#
#   scripts/bench/test-record.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
out=$("$here/record.sh" --device bench-x --dry-run 2>&1)
rc=$?
check "dry run exits 0 (got $rc)" "$([ "$rc" = 0 ] && echo ok)"
for arm in off ring ring-nologs take:1280 take:full; do
  for act in idle swipe; do
    check "plan lists $arm / $act" "$(printf '%s' "$out" | grep -q "^arm $arm / $act:" && echo ok)"
  done
done
check "take:full asks for max_size 0" "$(printf '%s' "$out" | grep -q 'record_start {device, video: {max_size: 0}}' && echo ok)"
out=$("$here/record.sh" --device bench-x --dry-run --quick --arms "ring" --activities idle --ring-seconds 120 2>&1)
one=no
[ "$(printf '%s\n' "$out" | grep -c '^arm ')" = 1 ] && printf '%s' "$out" | grep -q 'seconds: 120' && one=ok
check "--arms, --activities and --ring-seconds narrow the plan" "$one"
refused() { # description, expected message, args...
  local d=$1 m=$2 o r
  shift 2
  o=$("$here/record.sh" "$@" 2>&1)
  r=$?
  check "$d (rc $r: $o)" "$([ "$r" = 2 ] && printf '%s' "$o" | grep -qe "$m" && echo ok)"
}
refused "no device is refused" "--device ID" --dry-run
refused "a protected device is refused" "protected" --device emulator-5554 --dry-run
refused "an unknown arm is refused" "unknown arm" --device x --arms bogus --dry-run
refused "an unknown activity is refused" "unknown activity" --device x --activities bogus --dry-run
refused "a bad window is refused" "not a whole number" --device x --window 3s --dry-run
refused "a bad swipe is refused" "four numbers" --device x --swipe "1 2" --dry-run
[ "$fails" = 0 ]
