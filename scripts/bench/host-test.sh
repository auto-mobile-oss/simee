#!/usr/bin/env bash
# A module's unit tests on host ART and on the JVM, through the same command (#4693): what
# `simee host-test` costs with its native backend against its stock one, `bazel test` of the
# module's target (docs/host-test.md). No device, no emulator, no KVM.
#
#   scripts/bench/host-test.sh [--simee BIN] [--project DIR] [--modules "MODULE@JOBS..."] [--runs N]
#                              [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
#   host-art  --backend native: the tests as dex on the pinned Android runtime
#   bazel     --backend stock: the tests as class files on the JDK, `bazel test` with its result
#             cache off
#
# --modules (":playground:demos@1 :test-plan-validation@1 :protocol@1 :protocol@2"): each module of
# --project (this checkout's ondevice/android) with how many processes share its test classes.
# Every module first runs once untimed with each backend, so what is timed is a second run: built,
# with a warm Bazel server. That run also decides whether the two can be compared: the runs must
# answer from the backend asked for and pass, and both must pass the same number of tests, or the
# module is left out with the reason. Each round times --runs (3) runs per backend, the backend that
# goes first alternating, and records the medians of:
#
#   command, s   the whole command, with Bazel's check that the build is up to date
#   tests, s     the answer's duration_ms: on host ART its processes alone, on the JVM all of
#                `bazel test`, whose own part isn't told apart
#
# A run that fails or passes another number of tests than the first counts as failed. simee runs in
# its own process (SIMEE_IN_PROCESS=1), so a server that is up isn't touched. Needs bazel or bazelisk
# and the host ART runtime (`simee host-test --install`); Linux x86_64 or a Mac with Apple silicon.
# --quick: one round, one run each, without :protocol.
# Reproduces docs/benchmarks.md "Unit tests on host ART" once a quiet run is published.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
project="$BENCH_REPO/ondevice/android"
modules=""
runs=3
while [ $# -gt 0 ]; do
  case $1 in
    --simee | --project | --modules | --runs)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --simee) BENCH_SIMEE=$2 ;;
        --project) project=$2 ;;
        --modules) modules=$2 ;;
        *) runs=$2 ;;
      esac
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
case $runs in '' | *[!0-9]* | 0) bench_die "--runs needs a number above 0" ;; *) ;; esac
short=":playground:demos@1 :test-plan-validation@1"
if [ "$BENCH_QUICK" = 1 ]; then
  runs=1
  modules=${modules:-$short}
fi
modules=${modules:-$short :protocol@1 :protocol@2}
read -r -a specs <<<"$modules"
for spec in "${specs[@]}"; do
  case $spec in
    :*@[1-9] | :*@[1-9][0-9]) ;;
    *) bench_die "--modules: expected :MODULE@JOBS, got $spec" ;;
  esac
done
case $(uname -s)-$(uname -m) in
  Linux-x86_64 | Darwin-arm64) ;;
  *) bench_skip "host ART runs on Linux x86_64 and on a Mac with Apple silicon" ;;
esac
command -v bazelisk >/dev/null || command -v bazel >/dev/null || bench_skip "no bazel or bazelisk"
[ -d "$project" ] || bench_die "no project at $project"
export SIMEE_IN_PROCESS=1

# read_answer FILE BACKEND: "SECONDS PASSED" of the answer in FILE, or "why" and what is wrong with it.
read_answer() {
  python3 -I - "$1" "$2" <<'PY'
import json, sys

try:
    v = json.load(open(sys.argv[1]))
except ValueError:
    print("why no JSON answer")
    sys.exit()
v = v.get("result", v)
if v.get("backend_used") != sys.argv[2]:
    print("why", v.get("backend_used"), "answered:", v.get("fallback_reason"))
elif v.get("passed") is not True or not v.get("ok"):
    print("why", v.get("status"), v.get("summary"))
else:
    print(f"{v['duration_ms'] / 1000:.3f} {v['ok']}")
PY
}

# run_once ARM SPEC: one run. Sets RUN_WALL and RUN_TESTS (s) and RUN_OK (the tests that passed), or
# all three to "failed" and RUN_WHY.
run_once() {
  local backend=native t0 line answer="$BENCH_WORK/answer.json"
  RUN_WHY=""
  [ "$1" = bazel ] && backend=stock
  t0=$(now)
  BENCH_CALL_TIMEOUT=1800 with_timeout "$BENCH_SIMEE" host-test --project "$project" --module "${2%@*}" \
    --jobs "${2##*@}" --backend "$backend" --json >"$answer" 2>"$BENCH_WORK/run.err"
  RUN_WALL=$(since "$t0" 3)
  line=$(read_answer "$answer" "$backend")
  case $line in
    [0-9]*)
      RUN_TESTS=${line% *}
      RUN_OK=${line#* }
      ;;
    *)
      RUN_WALL=failed RUN_TESTS=failed RUN_OK=failed
      RUN_WHY="${line#why } $(tail -3 "$BENCH_WORK/run.err" | tr '\n' ' ' | cut -c1-400)"
      ;;
  esac
}

bench_start host-test
simee_ready
ready=()
passed=()
for spec in "${specs[@]}"; do
  bench_log "building $spec and running it once with each backend, untimed"
  run_once host-art "$spec"
  native=$RUN_OK
  [ "$native" = failed ] || run_once bazel "$spec"
  if [ "$RUN_OK" = failed ]; then
    bench_log "$spec is left out: $RUN_WHY"
  elif [ "$native" != "$RUN_OK" ]; then
    bench_log "$spec is left out: $native tests pass on host ART and $RUN_OK on the JVM"
  else
    ready+=("$spec")
    passed+=("$native")
  fi
done
[ ${#ready[@]} -gt 0 ] || bench_die "no module can be compared"

label() {
  local jobs=${1##*@}
  if [ "$jobs" = 1 ]; then echo "${1%@*}, 1 process"; else echo "${1%@*}, $jobs processes"; fi
}
note=""
for i in "${!ready[@]}"; do note+="${ready[$i]%@*} ${passed[$i]} tests, "; done
note="Same tests passed on both (${note%, }); the median of $runs warm runs per round."
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  order=(host-art bazel)
  [ $((BENCH_ROUND % 2)) = 0 ] && order=(bazel host-art)
  for i in "${!ready[@]}"; do
    spec=${ready[$i]}
    for arm in "${order[@]}"; do
      walls="" tests=""
      for _ in $(seq 1 "$runs"); do
        run_once "$arm" "$spec"
        if [ "$RUN_OK" != "${passed[$i]}" ]; then
          bench_log "$arm $spec: $RUN_OK of ${passed[$i]} tests passed ${RUN_WHY:-}"
          walls=failed tests=failed
          break
        fi
        walls+="$RUN_WALL"$'\n' tests+="$RUN_TESTS"$'\n'
      done
      if [ "$walls" != failed ]; then
        walls=$(printf %s "$walls" | median)
        tests=$(printf %s "$tests" | median)
      fi
      bench_sample "$arm" "$(label "$spec"): command, s" "$walls"
      bench_sample "$arm" "$(label "$spec"): tests, s" "$tests"
    done
  done
  bench_checkpoint "host-art,bazel" "$note"
done
