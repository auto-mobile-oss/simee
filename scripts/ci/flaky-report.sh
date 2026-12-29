#!/usr/bin/env bash
# The tests that passed only on nextest's retry (#3943) and those that failed every try (#4324), from
# the JUnit report one nextest run wrote: a ::warning:: or an ::error title=failed test:: annotation
# each and a list in the job summary. Reports only: always exits 0 (nextest failed the job already).
#
#   scripts/ci/flaky-report.sh [report]      # default target/nextest/ci/junit.xml
#
# Every run of a job writes the same report, so a job with several runs calls this after each one.
# It deletes the report once read: a later run that stops before writing one then finds none,
# instead of a previous run's flaky tests (a self-hosted runner keeps its target directory).
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
report=${1:-target/nextest/ci/junit.xml}
if [ ! -f "$report" ]; then
  echo "flaky-report: no JUnit report at $report (the run stopped before writing one)"
  exit 0
fi
out=$(python3 -I "$here/slow-tests.py" --flaky --report "$report" 2>&1)
rc=$?
rm -f "$report"
echo "$out"
if [ "$rc" != 0 ]; then
  echo "::warning title=Flaky-test report::$report could not be read (exit $rc)"
  exit 0
fi
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  # The annotations are for the log; the summary gets the Markdown only.
  grep -vE '^::(warning|error) ' <<<"$out" >>"$GITHUB_STEP_SUMMARY"
  echo >>"$GITHUB_STEP_SUMMARY"
fi
exit 0
