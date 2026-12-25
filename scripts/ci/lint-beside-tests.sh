#!/usr/bin/env bash
# Runs a job's lints beside its tests instead of before or after them (docs/build.md "Lints beside the
# tests on Windows"). Cargo locks a target directory for a whole build, so two builds in one directory
# take turns, though each leaves CPUs idle while one long crate compiles. It is for a job whose build is
# a chain: `windows (big)` builds many crates that don't wait for each other, and gained nothing. The lints get a copy of the
# restored target directory: about 1.1 GB, 2 to 3 s on a hosted Windows runner.
#
#   scripts/ci/lint-beside-tests.sh <lint command> [<lint command>...] -- <test command> [<arg>...]
#
# Each lint command is one string, run by `bash -c` in the order given, a later one even when an earlier
# one failed. The tests' output shows as they run and the lints' after both are done. Exits 1 when any
# command failed, naming each. The copy goes to $RUNNER_TEMP (or a temporary directory) and is not saved
# by any cache step.
set -uo pipefail

lints=()
while [[ $# -gt 0 && $1 != -- ]]; do
  lints+=("$1")
  shift
done
if [[ ${#lints[@]} -eq 0 || $# -lt 2 ]]; then
  echo "usage: scripts/ci/lint-beside-tests.sh <lint command> [<lint command>...] -- <test command> [<arg>...]" >&2
  exit 2
fi
shift

work=$(mktemp -d "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/lint-beside-tests.XXXXXX") || exit 1
target=${CARGO_TARGET_DIR:-target}
if [[ -d $target ]]; then
  # `-p`: cargo compares modification times.
  cp -Rp "$target" "$work/target" || exit 1
fi

(
  export CARGO_TARGET_DIR="$work/target"
  status=0
  for lint in "${lints[@]}"; do
    echo "+ $lint"
    start=$SECONDS
    if bash -c "$lint"; then
      echo "lint-beside-tests: passed in $((SECONDS - start)) s: $lint"
    else
      echo "lint-beside-tests: FAILED in $((SECONDS - start)) s: $lint"
      status=1
    fi
  done
  exit "$status"
) >"$work/lint.log" 2>&1 &
lint_pid=$!

start=$SECONDS
tests=0
"$@" || tests=$?
echo "lint-beside-tests: tests exited $tests after $((SECONDS - start)) s"

lint_status=0
wait "$lint_pid" || lint_status=$?
cat "$work/lint.log"
rm -rf "$work"

[[ $tests -eq 0 ]] || echo "::error::the tests failed (exit $tests): $*"
[[ $lint_status -eq 0 ]] || echo "::error::a lint failed: see the FAILED line in its output after the tests"
[[ $tests -eq 0 && $lint_status -eq 0 ]]
