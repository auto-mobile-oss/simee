#!/usr/bin/env bash
# Tests for the partial results of lib.sh (bench_checkpoint) and the time budget linux-kvm.sh runs
# its rounds under (bench_budget_allows), with no device and no emulator: a run killed between
# rounds leaves a result that summarize.py check judges on the rounds it finished (#2267).
#
#   scripts/bench/test-checkpoint.sh
# shellcheck disable=SC2030,SC2031 # each run is a subshell on purpose: its variables stay in it
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# On one of GitHub's own runners a result is a class of its own (#453): the records here are any other host's.
unset RUNNER_ENVIRONMENT
work=$(mktemp -d "${TMPDIR:-/tmp}/test-checkpoint.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
yes_if() { if "$@"; then echo ok; fi; }
no_if() { if ! "$@"; then echo ok; fi; }

# A run of N rounds, killed by SIGKILL (no trap, no final write) after the Nth checkpoint, as a
# job timeout does it. Prints the result file.
killed_run() { # rounds
  local out=$work/out-$1 n
  (
    BENCH_OUT=$out
    # shellcheck disable=SC1091 # the script under test
    . "$here/lib.sh"
    bench_log() { :; }
    BENCH_QUIET_GATE=0
    bench_start checkpoint-test
    for n in $(seq 1 "$1"); do
      BENCH_ROUND=$n
      bench_sample arm-a "boot, s" "$((10 + n))"
      bench_sample arm-b "boot, s" "$((20 + n))"
      bench_checkpoint "arm-a,arm-b" "note" >/dev/null
    done
    kill -KILL "$BASHPID"
  ) 2>/dev/null
  find "$out" -name 'checkpoint-test-*.json' ! -name '*.host.json'
}

r3=$(killed_run 3)
check "one result file, written by the checkpoints" "$([ -n "$r3" ] && [ "$(grep -c . <<<"$r3")" = 1 ] && echo ok)"
check "the killed run's result says 3 rounds" "$(python3 -I -c 'import json,sys; sys.exit(json.load(open(sys.argv[1]))["record"]["rounds"] != 3)' "$r3" && echo ok)"
check "its medians are those of the finished rounds" "$(python3 -I -c 'import json,sys; sys.exit(json.load(open(sys.argv[1]))["medians"]["arm-a"]["boot, s"] != 12)' "$r3" && echo ok)"
verdict=$(python3 -I "$here/summarize.py" check "$r3" 2>&1)
check "check reads 3 finished rounds (only the quiet gate is left): $verdict" "$(grep -q 'quiet gate did not run' <<<"$verdict" && ! grep -q 'rounds? (publishing needs' <<<"$verdict" && echo ok)"

r2=$(killed_run 2)
verdict=$(python3 -I "$here/summarize.py" check "$r2" 2>&1)
check "check refuses 2 finished rounds, and says so: $verdict" "$(grep -q '2 rounds (publishing needs 3' <<<"$verdict" && echo ok)"

# A checkpoint rewrites one file: it never leaves a file per round.
check "a 3-round run left one result and one host record" "$([ "$(find "$work/out-3" -name '*.json' | grep -c .)" = 2 ] && echo ok)"

# bench_finish after checkpoints writes the same file.
(
  BENCH_OUT=$work/out-final
  # shellcheck disable=SC1091
  . "$here/lib.sh"
  bench_log() { :; }
  BENCH_QUIET_GATE=0
  bench_start checkpoint-test
  BENCH_ROUND=1
  bench_sample arm-a "boot, s" 5
  bench_checkpoint "arm-a" >/dev/null
  BENCH_ROUND=2
  bench_sample arm-a "boot, s" 6
  bench_finish "arm-a" >/dev/null
) 2>/dev/null
check "bench_finish overwrites the checkpoint's file" "$([ "$(find "$work/out-final" -name '*.json' ! -name '*.host.json' | grep -c .)" = 1 ] && python3 -I -c 'import json,sys; sys.exit(json.load(open(sys.argv[1]))["record"]["rounds"] != 2)' "$(find "$work/out-final" -name 'checkpoint-test-*.json' ! -name '*.host.json')" && echo ok)"

# Called the way linux-kvm.sh does (table to a file, not a command substitution), BENCH_RESULT
# survives, and every checkpoint rewrites the one file.
(
  BENCH_OUT=$work/out-global
  # shellcheck disable=SC1091
  . "$here/lib.sh"
  bench_log() { :; }
  BENCH_QUIET_GATE=0
  bench_start checkpoint-test
  for n in 1 2; do
    BENCH_ROUND=$n
    bench_sample arm-a "boot, s" "$n"
    bench_checkpoint "arm-a" "note" >"$BENCH_WORK/table.txt"
    [ -f "$BENCH_RESULT" ] || exit 1
    echo "$BENCH_RESULT" >"$work/global-result-$n"
  done
) 2>/dev/null
check "BENCH_RESULT is set in the caller and the same file is rewritten" "$([ -s "$work/global-result-2" ] && cmp -s "$work/global-result-1" "$work/global-result-2" && [ "$(find "$work/out-global" -name '*.json' ! -name '*.host.json' | grep -c .)" = 1 ] && echo ok)"

# A write that fails midway leaves the previous result whole and no temp file behind.
atomic=$(
  python3 -I - "$here" "$work/atomic.json" <<'PY'
import json, os, sys
sys.path.insert(0, sys.argv[1])
import summarize
path = sys.argv[2]
summarize.write_json(path, {'rounds': 1})
try:
    summarize.write_json(path, {'rounds': object()})
except TypeError:
    pass
ok = json.load(open(path)) == {'rounds': 1} and not [f for f in os.listdir(os.path.dirname(path)) if '.tmp' in f]
print('ok' if ok else 'bad')
PY
)
check "a failed write keeps the old result and leaves no temp file" "$atomic"

# The budget: minutes, then seconds used, the longest round so far, rounds done.
# shellcheck disable=SC1091
. "$here/lib.sh"
check "no budget always allows another round" "$(yes_if bench_budget_allows 0 99999 9999 4)"
check "the first round always runs, even over the budget" "$(yes_if bench_budget_allows 10 0 9999 0)"
check "a round that fits is allowed (1200 + 540 <= 1800)" "$(yes_if bench_budget_allows 30 1200 540 3)"
check "a round that fits exactly is allowed (1260 + 540 = 1800)" "$(yes_if bench_budget_allows 30 1260 540 3)"
check "a round that would run over is not (1300 + 540 > 1800)" "$(no_if bench_budget_allows 30 1300 540 3)"
# 2 vCPUs at 9 minutes a round in a 200 minute budget: 22 rounds fit, so 15 requested all run; 14
# minutes a round: 14 rounds.
rounds_for() { # budget min, round s: how many rounds the loop runs
  local used=0 done=0 n
  for n in $(seq 1 99); do
    bench_budget_allows "$1" "$used" "$2" "$done" || break
    used=$((used + $2))
    done=$n
  done
  echo "$done"
}
check "9 min rounds in a 200 min budget: 22 rounds" "$([ "$(rounds_for 200 540)" = 22 ] && echo ok)"
check "21 min rounds in a 200 min budget: 9 rounds" "$([ "$(rounds_for 200 1260)" = 9 ] && echo ok)"
check "a 300 min round still runs once" "$([ "$(rounds_for 200 18000)" = 1 ] && echo ok)"

# with_timeout kills a hung call and passes a quick one through.
SECONDS=0
BENCH_CALL_TIMEOUT=1 with_timeout sleep 30
rc=$?
check "a hung call is killed after the timeout (rc $rc, ${SECONDS} s)" "$([ "$rc" = 124 ] && [ "$SECONDS" -lt 10 ] && echo ok)"
check "a quick call's status passes through" "$([ "$(
  with_timeout true
  echo $?
)" = 0 ] && [ "$(
  with_timeout false
  echo $?
)" = 1 ] && echo ok)"
[ "$fails" = 0 ]
