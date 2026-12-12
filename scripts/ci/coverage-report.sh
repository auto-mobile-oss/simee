#!/usr/bin/env bash
# The linux-coverage job's report step: `cargo llvm-cov report` with the line floor, and the
# #758 prune only when the report fails.
#
# A child killed while its profile runtime writes at exit leaves a truncated .profraw, and one
# unreadable profile fails the whole merge after every test passed (#758). Checking every profile
# first cost 48-76 s per run (`llvm-profdata show` on 9653 files) and dropped nothing in 7 sampled
# runs (#3233), so the check now runs after a failed report: prune, then report once more. The
# step's status is the second report's, so a run whose only problem was a truncated profile passes
# with a warning naming the dropped files (scripts/coverage-prune.sh prints each one's name, size,
# write time and first bytes).
#
# Only a report that never got to its table (the merge failed) is retried. One that printed its
# TOTAL row and then failed is under the floor: every profile merged, so pruning and merging a
# second time would cost minutes (#3426) and change nothing.
#
#   scripts/ci/coverage-report.sh <profraw dir>
#
# CARGO_LLVM_COV_FLOOR overrides the 85% floor; COVERAGE_PRUNE overrides the prune script.
# GITHUB_STEP_SUMMARY, when set, gets the report and any warning.
set -uo pipefail

here=$(cd "$(dirname "$0")" && pwd)
dir=${1:?usage: coverage-report.sh <profraw dir>}
floor=${CARGO_LLVM_COV_FLOOR:-85}
prune=${COVERAGE_PRUNE:-$here/../coverage-prune.sh}
summary=${GITHUB_STEP_SUMMARY:-/dev/null}
work=$(mktemp -d "${TMPDIR:-/tmp}/coverage-report.XXXXXX")
trap 'rm -rf "$work"' EXIT

report() { # output file
  cargo llvm-cov report --profile ci --summary-only --fail-under-lines "$floor" 2>&1 | tee "$1"
  return "${PIPESTATUS[0]}"
}

t0=$SECONDS
report "$work/report.txt"
status=$?
echo "coverage-report: report took $((SECONDS - t0)) s (status $status)"
pruned=
if [ "$status" -ne 0 ] && ! grep -q '^TOTAL' "$work/report.txt"; then
  echo "coverage-report: report failed (status $status); pruning unreadable profiles (#758) and retrying once"
  "$prune" "$dir" 2>&1 | tee "$work/prune.txt"
  t0=$SECONDS
  report "$work/report.txt"
  status=$?
  echo "coverage-report: second report took $((SECONDS - t0)) s (status $status)"
  pruned=$(grep 'coverage-prune: dropping unreadable profile' "$work/prune.txt" || true)
fi

{
  echo '### Coverage (Linux)'
  echo '```text'
  cat "$work/report.txt"
  echo '```'
  if [ -n "$pruned" ]; then
    echo
    echo "Coverage: the first report failed; $(grep -c . <<<"$pruned") unreadable .profraw file(s) were dropped and the report ran again (#758):"
    echo '```text'
    echo "$pruned"
    echo '```'
  fi
} >>"$summary"
exit "$status"
