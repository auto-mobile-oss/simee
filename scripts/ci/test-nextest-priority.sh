#!/usr/bin/env bash
# Tests for scripts/ci/nextest-priority.py on job-log fixtures and a real nextest JUnit report
# (scripts/ci/testdata/nextest-priority/, scripts/ci/testdata/slow-tests/junit-real.xml):
#
#   bash scripts/ci/test-nextest-priority.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
script="$here/nextest-priority.py"
data="$here/testdata/nextest-priority"
fails=0
if ! command -v python3 >/dev/null 2>&1; then
  echo "skip nextest-priority test: python3 not installed"
  exit 0
fi
# check <description> <expected exit> <output pattern> <args...>
check() {
  local desc=$1 want=$2 pat=$3 out rc
  shift 3
  out=$(python3 -I "$script" "$@" 2>&1)
  rc=$?
  out=${out//$'\n'/ }
  if [ "$rc" = "$want" ] && grep -Eq -- "$pat" <<<"$out"; then
    echo "ok   $desc"
  else
    echo "FAIL $desc: exit $rc (want $want), pattern '$pat'"
    printf '     %s\n' "$out"
    fails=$((fails + 1))
  fi
}
runs=("$data/run1.log" "$data/run2.log" "$data/run3.log")
check "a test over the top tier in every run gets its priority" 0 "binary_id\(=pkg\) & test\(=slow::tier_one\)\)\s+'''\s+priority = 100" "${runs[@]}"
check "a test in the second tier gets the lower priority" 0 "binary_id\(=pkg::bin\) & test\(=slow::tier_two\)\)\s+'''\s+priority = 50" "${runs[@]}"
listed=$(python3 -I "$script" "${runs[@]}") || listed="FAILED"
if [ "$listed" = FAILED ] || grep -Eq 'once_slow|fast' <<<"$listed"; then
  echo "FAIL a test slow in one run only, or a fast one, was listed"
  fails=$((fails + 1))
else
  echo "ok   a test slow in one run only, and a fast one, are left out"
fi
check "--tiers moves the cut" 0 "once_slow" --tiers 0.1:10 "${runs[@]}"
check "a JUnit report is read like a log" 0 "binary_id\(=simee-hostclock\) & test\(=tests::mono_ns_advances_with_real_time\)\)\s+'''\s+priority = 70" --tiers 0.03:70 "$here/testdata/slow-tests/junit-real.xml"
check "a bad --tiers says so" 2 "--tiers is SECONDS:PRIORITY" --tiers x "${runs[@]}"
check "an input with no passed tests fails" 2 "no passed tests" /dev/null
[ "$fails" = 0 ]
