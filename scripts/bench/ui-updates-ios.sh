#!/usr/bin/env bash
# What `ui_updates` costs the SwiftUI app it measures, on an iOS simulator booted by simee: the app's
# CPU and frame rate with the tracer off, idle (inserted, not recording) and recording, the trace's
# bytes per second, and the call's own wall time beyond its window (#1241).
#
#   scripts/bench/ui-updates-ios.sh [--device-type TYPE] [--runtime ID] [--window S] [--settle S]
#                                   [--simee BIN] [--dry-run] [--rounds N] [--quick] [--out DIR]
#
# The app is docs/research/swiftui-updates/'s sample, built release with swiftc and run with
# `-autodrive 1` (4 counter ticks a second, a list scrolled once a second, one animated view).
# Creates a simulator, boots it once uncounted, installs the app and deletes the simulator at the end.
# Each round runs three arms, their order rotating from round to round, each from a fresh launch
# that settles --settle s (10), then is measured over --window s (15):
#   off        plain `launch`: the app without the tracer library
#   idle       `launch {ui_trace: true}`: the library inserted, nothing recording
#   recording  the same launch, measured across one `ui_updates {source: "trace", keep_trace: true}`
#              call of --window s
# Per arm: the app's CPU (user + system from ps, as a % of a core over the interval) and its frame
# rate (the animated view's body count in the app's own probe.json, per second). For the recording
# arm also: trace bytes per second (the kept .ag-trace over the trace's own duration) and the call's
# extra wall time beyond the window. The interval of the recording arm is the whole call, so the
# tracer's start and stop are inside its CPU.
# Trace level 3 (skips and causes, #733, #735) is not measured: `ui_updates` starts level 1 only.
# --dry-run prints the plan and exits: no gate, no build, no simulator.
# --quick: one round, --window 8, --settle 5.
# Reproduces docs/benchmarks.md "UI updates: what the source costs the app", iOS.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
type="iPhone 17"
runtime=""
window=""
settle=""
dry=0
app_id=dev.simee.research.updates
while [ $# -gt 0 ]; do
  case $1 in
    --device-type)
      type=$2
      shift 2
      ;;
    --runtime)
      runtime=$2
      shift 2
      ;;
    --window)
      window=$2
      shift 2
      ;;
    --settle)
      settle=$2
      shift 2
      ;;
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  window=${window:-8}
  settle=${settle:-5}
fi
window=${window:-15}
settle=${settle:-10}
for v in window settle; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a whole number of seconds" ;; *) ;; esac
done
[ "$window" -ge 1 ] || bench_die "--window needs at least 1 second"

if [ "$dry" = 1 ]; then
  cat <<PLAN
ui-updates-ios.sh plan (dry run: nothing is built, created or booted)
  device        $type, runtime ${runtime:-the newest iOS runtime}
  app           docs/research/swiftui-updates (release, swiftc), $app_id, -autodrive 1
  rounds        $BENCH_ROUNDS
  per round     arms off, idle, recording (order rotating), each: fresh launch, ${settle} s settle, ${window} s measured
  arm off       launch (no tracer library)
  arm idle      launch {ui_trace: true}: library inserted, nothing recording
  arm recording one ui_updates {source: trace, duration_s: $window, keep_trace: true} call, measured across the call
  measures      app CPU (% of a core, ps), frame rate (the app's probe.json), trace bytes/s, call wall minus window
  quiet gate    $([ "$BENCH_QUIET_GATE" = 1 ] && echo "on (scripts/bench/quiet.sh)" || echo "off (--no-quiet-gate): a smoke run, not publishable")
  result        ${BENCH_OUT:-bench/results}/ui-updates-ios-<time>.json and its .host.json
  check         python3 -I scripts/bench/summarize.py check <result.json>
PLAN
  exit 0
fi

ios_env
runtime=${runtime:-$(ios_runtime)}
[ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
bench_start ui-updates-ios
simee_ready
"$BENCH_REPO/docs/research/swiftui-updates/build.sh" "$BENCH_WORK" release >"$BENCH_WORK/build.out" 2>&1 ||
  {
    cat "$BENCH_WORK/build.out" >&2
    bench_die "building the sample app failed"
  }
ios_create "simee-bench-uiupd-$$" "$type" "$runtime"
udid=$IOS_UDID
SIMEE_IN_PROCESS=1 "$BENCH_SIMEE" boot "$udid" --timeout 600 >"$BENCH_WORK/boot.out" 2>&1 ||
  {
    cat "$BENCH_WORK/boot.out" >&2
    bench_die "simee boot $udid failed"
  }
xcrun simctl install "$udid" "$BENCH_WORK/UpdatesSample-release.app" || bench_die "installing the sample app failed"
sock_dir
sock="$SOCK_DIR/s.sock"
serve_start "$BENCH_SIMEE" "$sock"
api() { SIMEE_SOCKET=$sock "$BENCH_SIMEE" "$@"; }
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# The animated view's body count so far, from the app's own probe.json.
frames_so_far() {
  python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1] + "/tmp/probe.json"))["counts"].get("PulseDot", 0))' "$data"
}
launch() { # arm: a fresh launch, its pid in APP_PID
  xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
  local trace=false
  [ "$1" = off ] || trace=true
  APP_PID=$(api call launch "{\"device\":\"$udid\",\"bundle_id\":\"$app_id\",\"args\":[\"-autodrive\",\"1\"],\"ui_trace\":$trace}" 2>/dev/null |
    python3 -I -c 'import json,sys; print(json.load(sys.stdin).get("pid", ""))')
  case $APP_PID in '' | *[!0-9]*) return 1 ;; *) ;; esac
  data=$(xcrun simctl get_app_container "$udid" "$app_id" data)
  sleep "$settle"
}
# report ARM CPU0 T0 FRAMES0: samples the arm's CPU and frame rate over the interval since T0.
report() { # arm cpu0 t0 frames0
  local cpu1 t1 frames1 dt
  cpu1=$(cpu_s "$APP_PID")
  t1=$(now)
  frames1=$(frames_so_far)
  dt=$(awk -v a="$t1" -v b="$3" 'BEGIN { print a - b }')
  bench_sample "$1" "app CPU, % of a core" "$(awk -v c1="$cpu1" -v c0="$2" -v d="$dt" 'BEGIN { printf "%.2f", 100 * (c1 - c0) / d }')"
  bench_sample "$1" "frame rate, fps" "$(awk -v f1="$frames1" -v f0="$4" -v d="$dt" 'BEGIN { printf "%.1f", (f1 - f0) / d }')"
}
arms=(off idle recording)
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  shift_n=$(((BENCH_ROUND - 1) % 3))
  order=("${arms[@]:shift_n}" "${arms[@]:0:shift_n}")
  for arm in "${order[@]}"; do
    if ! launch "$arm"; then
      bench_sample "$arm" "app CPU, % of a core" "no-launch"
      continue
    fi
    cpu0=$(cpu_s "$APP_PID")
    t0=$(now)
    f0=$(frames_so_far)
    if [ "$arm" = recording ]; then
      line=$(python3 -I "$BENCH_DIR/ui-updates-call.py" "$sock" "$udid" "$app_id" trace "$window" --keep-trace) ||
        {
          bench_sample "$arm" "ui_updates call extra wall, ms" "failed"
          continue
        }
      bench_log "recording: $line"
      report "$arm" "$cpu0" "$t0" "$f0"
      bench_sample "$arm" "ui_updates call extra wall, ms" "$(field call_extra_ms "$line")"
      bytes=$(field trace_bytes "$line")
      dur=$(field duration_ms "$line")
      if [ -n "$bytes" ] && [ -n "$dur" ]; then
        bench_sample "$arm" "trace, KB/s" "$(awk -v b="$bytes" -v d="$dur" 'BEGIN { printf "%.1f", b / 1000 / (d / 1000) }')"
      fi
    else
      sleep "$window"
      report "$arm" "$cpu0" "$t0" "$f0"
    fi
  done
done
xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
bench_finish "off,idle,recording" "$type, $runtime, sample app release build -autodrive 1, ${settle} s settle, ${window} s windows; ui_updates source trace (level 1). CPU from ps over the interval, frames from the app's PulseDot counter."
