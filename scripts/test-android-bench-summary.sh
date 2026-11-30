#!/usr/bin/env bash
# Tests for android-bench-summary.sh on synthetic android-bench result lines (no device).
#
#   scripts/test-android-bench-summary.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
sum="$here/android-bench-summary.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-bench-summary.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { if [ "$2" = ok ]; then echo "ok   $1"; else
  echo "FAIL $1"
  fails=$((fails + 1))
fi; }
has() { grep -qF -- "$1" <<<"$2" && echo ok || echo no; }
status() {
  "$@" >/dev/null 2>&1
  [ $? = 2 ] && echo ok || echo no
}
result() { # label vcpu0_runs [kind]
  echo "label=$1 kind=${3:-emu} state=booted boot_s=9.1 cpu_s=30.0 vcpu0_runs=$2 load1_start=0.4 load1_boot=0.5 starved=no stop_s=0.2"
}
{
  result a 100000
  result b 104000
  result c 96000
  result d 20000
} >"$work/four.result"
out=$("$sum" "$work/four.result")
check "a run far below the others' median is starved" "$(has 'd vcpu0_runs=20000 median_others=100000 ratio=0.20 verdict=starved' "$out")"
check "a run near the median is ok" "$(has 'a vcpu0_runs=100000 median_others=96000 ratio=1.04 verdict=ok' "$out")"
check "the count line" "$(has 'runs=4 with_vcpu0=4 starved=1 fraction=0.5' "$out")"
check "the others' median ignores the run itself" "$(has 'b vcpu0_runs=104000 median_others=96000 ratio=1.08 verdict=ok' "$out")"

{
  result a 100
  result b 100
  result c 50
  result d 49
} >"$work/edge.result"
out=$("$sum" "$work/edge.result")
check "exactly the fraction is ok" "$(has 'c vcpu0_runs=50 median_others=100 ratio=0.50 verdict=ok' "$out")"
check "just under the fraction is starved" "$(has 'd vcpu0_runs=49 median_others=100 ratio=0.49 verdict=starved' "$out")"

{
  result a 100
  result b 100
  result c 80
} >"$work/mid.result"
check "80% is ok at the default" "$(has 'starved=0' "$("$sum" "$work/mid.result")")"
check "80% is starved at VCPU0_FRACTION=0.9" "$(has 'c vcpu0_runs=80 median_others=100 ratio=0.80 verdict=starved' "$(VCPU0_FRACTION=0.9 "$sum" "$work/mid.result")")"

{
  result a 100
  result b 100
  result s "" stock
  result c 10
} >"$work/mixed.result"
out=$("$sum" "$work/mixed.result")
check "a run with no vcpu0_runs is n/a" "$(has 's vcpu0_runs= median_others= ratio= verdict=n/a' "$out")"
check "n/a runs stay out of the medians" "$(has 'runs=4 with_vcpu0=3 starved=1' "$out")"

result a 5 >"$work/one.result"
check "a lone run is n/a" "$(has 'a vcpu0_runs=5 median_others= ratio= verdict=n/a' "$("$sum" "$work/one.result")")"

check "a missing file is status 2" "$(status "$sum" "$work/missing.result")"
check "a fraction above 1 is status 2" "$(VCPU0_FRACTION=2 status "$sum" "$work/one.result")"
check "a non-number fraction is status 2" "$(VCPU0_FRACTION=abc status "$sum" "$work/one.result")"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
