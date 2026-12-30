#!/bin/bash
# Runs a Rust test program's tests each in a process of its own, as `cargo nextest` does in the other jobs: tests that share a
# port, a signal handler or an environment variable can't disturb each other. Bazel's `--run_under` on grotz
# (`.bazelrc`'s rbe-rust, docs/bazel.md "Tests").
#
#   one_process.sh TEST-PROGRAM [ARGS]    # ARGS pick the tests, as they do for the program: a name, --skip NAME
#
# SIMEE_ONE_PROCESS=0 runs the program as it is: for one with a `main` of its own, which can't list its tests.
bin=$1
shift
if [[ ${SIMEE_ONE_PROCESS:-1} == 0 ]]; then exec "$bin" "$@"; fi

list=$("$bin" --list --format terse "$@") || exit 1
names=$(sed -n 's/: test$//p' <<<"$list")
if [[ -z $names ]]; then
  echo "no tests"
  exit 0
fi
out=$(mktemp -d "${TEST_TMPDIR:-${TMPDIR:-/tmp}}/one-process.XXXXXX") || exit 1
trap 'rm -rf "$out"' EXIT
export ONE_PROCESS_BIN=$bin ONE_PROCESS_OUT=$out
# A test that passes prints one line; one that fails, all of its output.
# shellcheck disable=SC2016 # the inner shell expands it
one='if "$ONE_PROCESS_BIN" --exact "$1" >"$ONE_PROCESS_OUT/$$" 2>&1; then
  grep -F "test $1 " "$ONE_PROCESS_OUT/$$" || echo "test $1 ... ok"
  rm -f "$ONE_PROCESS_OUT/$$"
  [[ $SECONDS -lt 5 ]] || echo "$SECONDS s $1" >"$ONE_PROCESS_OUT/slow.$$"
else
  code=$?
  { echo "---- $1: exit code $code"; cat "$ONE_PROCESS_OUT/$$"; }
  exit 1
fi'
tr '\n' '\0' <<<"$names" | xargs -0 -n 1 -P "$(getconf _NPROCESSORS_ONLN)" bash -c "$one" _
status=$?
# The whole target waits for its slowest test, however many run at once.
slow=$(cat "$out"/slow.* 2>/dev/null | sort -rn | head -n 10)
[[ -z $slow ]] || printf 'slowest tests, of those that took 5 s or more:\n%s\n' "$slow"
echo "$(wc -l <<<"$names" | tr -d ' ') tests, each in its own process: $([[ $status == 0 ]] && echo passed || echo FAILED)"
[[ $status == 0 ]]
