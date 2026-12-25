#!/usr/bin/env bash
# Tests for scripts/ci/slow-tests.py on a real nextest report and a hand-edited copy
# (scripts/ci/testdata/slow-tests/README.md):
#
#   bash scripts/ci/test-slow-tests.sh
set -uo pipefail
# The cases that need annotations set GITHUB_ACTIONS themselves; CI's own value must not leak in.
unset GITHUB_ACTIONS GITHUB_STEP_SUMMARY
here=$(cd "$(dirname "$0")" && pwd)
script="$here/slow-tests.py"
data="$here/testdata/slow-tests"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-slow-tests.XXXXXX")
trap 'rm -rf "$work"' EXIT
if ! command -v python3 >/dev/null 2>&1; then
  echo "skip slow-tests test: python3 not installed"
  exit 0
fi
fails=0
slow() { python3 -I "$script" "$@"; }
# check <description> <expected exit> <output pattern or ""> <slow-tests.py args...>
check() {
  local desc=$1 want=$2 pat=$3 out rc
  shift 3
  out=$(slow "$@" 2>&1)
  rc=$?
  if [ "$rc" = "$want" ] && { [ -z "$pat" ] || grep -Eq -- "$pat" <<<"$out"; }; then
    echo "ok   $desc"
  else
    echo "FAIL $desc: exit $rc (want $want), pattern '$pat'"
    printf '     %s\n' "${out//$'\n'/$'\n'     }"
    fails=$((fails + 1))
  fi
}
none="$work/none"
slow_test="simee-hostclock tests::mono_ns_advances_with_real_time"

# The real report: slowest first (0.036, 0.019, then a 0.018 s tie broken by name).
# shellcheck disable=SC2016 # the backticks are literal, for sed
order=$(slow --report "$data/junit-real.xml" --baseline "$none" --top 3 | grep -E '^\| [0-9]' | sed -E 's/^\| ([0-9]+) .*`([^`]+)`.*/\1 \2/')
if [ "$order" = $'1 tests::mono_ns_advances_with_real_time\n2 tests::the_timebase_is_a_ratio_and_known_on_this_host\n3 tests::header_and_layout' ]; then
  echo "ok   the real report lists its slowest tests in order"
else
  echo "FAIL the real report order: $order"
  fails=$((fails + 1))
fi
check "the real report passes with no baseline" 0 "Slowest tests \(7 run\)" --report "$data/junit-real.xml" --baseline "$none"
check "--top limits the rows" 0 "" --report "$data/junit-real.xml" --baseline "$none" --top 2

# The edited copy.
check "a new test over the budget fails" 1 "mono_ns_advances_with_real_time. took 4.250 s" --report "$data/junit-slow.xml" --baseline "$none"
echo "$slow_test 4.250" >"$work/allowed"
check "the same test in the baseline passes" 0 "baseline" --report "$data/junit-slow.xml" --baseline "$work/allowed"
echo "$slow_test 3.000" >"$work/grown"
check "a baseline test that grew past the margin fails" 1 "grew from 3.000 s to 4.250 s" --report "$data/junit-slow.xml" --baseline "$work/grown"
check "a wider margin lets it pass" 0 "" --report "$data/junit-slow.xml" --baseline "$work/grown" --margin 0.5
check "a larger budget lets a new test pass" 0 "" --report "$data/junit-slow.xml" --baseline "$none" --budget 5

# GitHub annotations only under GITHUB_ACTIONS.
out=$(GITHUB_ACTIONS=true slow --report "$data/junit-slow.xml" --baseline "$none")
out2=$(slow --report "$data/junit-slow.xml" --baseline "$none")
if grep -q '^::warning title=Slow test::' <<<"$out" && ! grep -q '^::warning' <<<"$out2"; then
  echo "ok   ::warning:: lines only under GITHUB_ACTIONS"
else
  echo "FAIL ::warning:: lines"
  fails=$((fails + 1))
fi

# --write-baseline regenerates the baseline, and it then accepts the report.
check "--write-baseline writes the slow tests" 0 "wrote 1 tests" --report "$data/junit-slow.xml" --baseline "$work/written" --write-baseline
if [ "$(cat "$work/written")" = "$slow_test 4.250" ]; then
  echo "ok   the written baseline is one sorted line per test"
else
  echo "FAIL the written baseline: $(cat "$work/written")"
  fails=$((fails + 1))
fi
check "the written baseline accepts the report" 0 "" --report "$data/junit-slow.xml" --baseline "$work/written"

# --flaky: tests that passed only on nextest's retry (#3943). Warn only: exit 0 either way.
check "--flaky on a report with none says so" 0 "\(0 of 7 run\)" --flaky --report "$data/junit-real.xml"
check "--flaky lists the test that passed on its retry" 0 'flk tests::passes_on_retry`' --flaky --report "$data/junit-flaky.xml"
out=$(slow --flaky --report "$data/junit-flaky.xml")
flaky_part=$(sed -n '/passed only on a retry (/,$p' <<<"$out")
if grep -q "1 of 3 run" <<<"$flaky_part" && ! grep -q "always_fails" <<<"$flaky_part" && ! grep -q "steady" <<<"$out"; then
  echo "ok   a test that failed every try is not flaky"
else
  echo "FAIL --flaky output: $out"
  fails=$((fails + 1))
fi
out=$(GITHUB_ACTIONS=true slow --flaky --report "$data/junit-flaky.xml")
out2=$(slow --flaky --report "$data/junit-flaky.xml")
if grep -q '^::warning title=Flaky test::flk tests::passes_on_retry' <<<"$out" && ! grep -q '^::warning' <<<"$out2"; then
  echo "ok   the flaky ::warning:: only under GITHUB_ACTIONS"
else
  echo "FAIL flaky ::warning::"
  fails=$((fails + 1))
fi
# A test that failed every try gets the annotation stale_base.py compares (#4324): its name alone.
if [ "$(grep '^::error' <<<"$out")" = "::error title=failed test::flk tests::always_fails" ] && ! grep -q '^::error' <<<"$out2" &&
  grep -q 'Failed tests (1 of 3 run)' <<<"$out2"; then
  echo "ok   a failed test is listed, with an ::error:: only under GITHUB_ACTIONS"
else
  echo "FAIL failed test ::error::: $out"
  fails=$((fails + 1))
fi
sed 's/<failure /<error /; s/<\/failure>/<\/error>/' "$data/junit-flaky.xml" >"$work/error.xml"
check "a test that could not start counts as failed" 0 "Failed tests \(1 of 3 run\)" --flaky --report "$work/error.xml"
out=$(GITHUB_ACTIONS=true slow --flaky --report "$data/junit-real.xml")
if ! grep -qE '^::|Failed tests' <<<"$out"; then
  echo "ok   a green report names no failed test"
else
  echo "FAIL a green report: $out"
  fails=$((fails + 1))
fi
check "--flaky on a missing report exits 2" 2 "cannot read the JUnit report" --flaky --report "$work/missing.xml"
check "the slow mode still passes on the flaky report" 0 "Slowest tests \(3 run\)" --report "$data/junit-flaky.xml" --baseline "$none"

# Bad input exits 2 with a message.
: >"$work/empty.xml"
echo '<testsuites/>' >"$work/nocases.xml"
echo '<testsuites><testcase name="t" classname="b" time="fast"/></testsuites>' >"$work/badtime.xml"
echo 'only two' >"$work/badbaseline"
check "an empty report exits 2" 2 "cannot read the JUnit report" --report "$work/empty.xml"
check "a report with no tests exits 2" 2 "no test cases" --report "$work/nocases.xml"
check "a malformed time exits 2" 2 "no numeric time" --report "$work/badtime.xml"
check "a missing report exits 2" 2 "cannot read the JUnit report" --report "$work/missing.xml"
check "a malformed baseline exits 2" 2 "expected .binary test seconds." --report "$data/junit-real.xml" --baseline "$work/badbaseline"

# scripts/ci/flaky-report.sh: the step a workflow runs after each nextest run (#3943).
wrap="$here/flaky-report.sh"
summary="$work/summary.md"
: >"$summary"
cp "$data/junit-flaky.xml" "$work/run1.xml"
out=$(GITHUB_ACTIONS=true GITHUB_STEP_SUMMARY="$summary" bash "$wrap" "$work/run1.xml")
rc=$?
if [ "$rc" = 0 ] && grep -q '^::warning title=Flaky test::flk tests::passes_on_retry' <<<"$out" &&
  grep -q '^::error title=failed test::flk tests::always_fails$' <<<"$out" && grep -q 'flk tests::always_fails' "$summary" &&
  grep -q 'flk tests::passes_on_retry' "$summary" && ! grep -q '^::' "$summary" && [ ! -e "$work/run1.xml" ]; then
  echo "ok   the wrapper annotates, writes the summary, exits 0 and consumes the report"
else
  echo "FAIL the wrapper on a flaky report: exit $rc: $out"
  fails=$((fails + 1))
fi
# A second run in the same job: the first one's flaky test was reported and is not reported again.
cp "$data/junit-real.xml" "$work/run1.xml"
out=$(GITHUB_ACTIONS=true GITHUB_STEP_SUMMARY="$summary" bash "$wrap" "$work/run1.xml")
if grep -q "(0 of 7 run)" <<<"$out" && ! grep -q '^::warning' <<<"$out"; then
  echo "ok   a later run reports its own report only"
else
  echo "FAIL the wrapper on a second run: $out"
  fails=$((fails + 1))
fi
out=$(GITHUB_ACTIONS=true bash "$wrap" "$work/missing.xml")
rc=$?
if [ "$rc" = 0 ] && grep -q "no JUnit report" <<<"$out"; then
  echo "ok   the wrapper on a missing report says so and exits 0"
else
  echo "FAIL the wrapper on a missing report: exit $rc: $out"
  fails=$((fails + 1))
fi
echo '<testsuites/>' >"$work/nocases2.xml"
out=$(GITHUB_ACTIONS=true bash "$wrap" "$work/nocases2.xml")
rc=$?
if [ "$rc" = 0 ] && grep -q '^::warning title=Flaky-test report::' <<<"$out"; then
  echo "ok   the wrapper on an unreadable report warns and exits 0"
else
  echo "FAIL the wrapper on a bad report: exit $rc: $out"
  fails=$((fails + 1))
fi

[ "$fails" = 0 ] && echo "all slow-tests checks passed" || echo "$fails check(s) failed"
[ "$fails" = 0 ]
