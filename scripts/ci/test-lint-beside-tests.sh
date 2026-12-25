#!/usr/bin/env bash
# Tests scripts/ci/lint-beside-tests.sh with plain commands: no cargo, no network.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
script=$here/lint-beside-tests.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
export RUNNER_TEMP=$tmp/runner
mkdir -p "$RUNNER_TEMP" "$tmp/repo/target/debug"
cd "$tmp/repo" || exit 1
echo dep >target/debug/dep
touch -t 202001010000 target/debug/dep
fails=0
check() { # name, ok|anything else
  if [[ $2 == ok ]]; then echo "ok: $1"; else
    echo "FAIL: $1: $2"
    fails=$((fails + 1))
  fi
}
run() { # args...; sets out and status
  out=$(bash "$script" "$@" 2>&1)
  status=$?
}

run "echo linted" -- echo tested
check "both pass" "$([[ $status == 0 && $out == *linted* && $out == *tested* ]] && echo ok || echo "$status: $out")"

run "false" "echo second lint" -- echo tested
check "a failed lint fails the step, and the next lint and the tests still run" \
  "$([[ $status == 1 && $out == *"FAILED in"*": false"* && $out == *"second lint"* && $out == *tested* ]] && echo ok || echo "$status: $out")"

run "echo linted" "true" -- bash -c 'exit 7'
check "failed tests fail the step and the lints still report" \
  "$([[ $status == 1 && $out == *"the tests failed (exit 7)"* && $out == *linted* ]] && echo ok || echo "$status: $out")"

run "false" -- false
check "both failures are named" "$([[ $status == 1 && $out == *"the tests failed"* && $out == *"a lint failed"* ]] && echo ok || echo "$status: $out")"

# shellcheck disable=SC2016 # expanded by the lint's own shell
run '[[ $CARGO_TARGET_DIR != target && $(cat "$CARGO_TARGET_DIR/debug/dep") == dep && ! "$CARGO_TARGET_DIR/debug/dep" -nt target/debug/dep ]] && touch "$CARGO_TARGET_DIR/debug/lint"' -- \
  bash -c '[[ -z ${CARGO_TARGET_DIR:-} ]]'
check "the lints use a copy with the same times, the tests the directory itself" "$([[ $status == 0 && ! -e target/debug/lint ]] && echo ok || echo "$status: $out")"

# Each waits for the other's file: run one after another, one of them would time out.
wait_for="for _ in \$(seq 100); do [[ -e $tmp/%s ]] && exit 0; sleep 0.1; done; exit 1"
# shellcheck disable=SC2059 # the format is the loop above
run "touch $tmp/lint; $(printf "$wait_for" tests)" -- bash -c "touch $tmp/tests; $(printf "$wait_for" lint)"
check "they run at the same time" "$([[ $status == 0 ]] && echo ok || echo "$status: $out")"

check "the copy is removed" "$(left=$(ls -A "$RUNNER_TEMP") && echo "${left:-ok}")"

rm -rf target
run "echo linted" -- echo tested
check "no target directory yet (no cache entry)" "$([[ $status == 0 ]] && echo ok || echo "$status: $out")"

run "echo linted"
check "no test command is a usage error" "$([[ $status == 2 ]] && echo ok || echo "$status: $out")"
run -- echo tested
check "no lint command is a usage error" "$([[ $status == 2 ]] && echo ok || echo "$status: $out")"

[[ $fails -eq 0 ]] || exit 1
echo ok
