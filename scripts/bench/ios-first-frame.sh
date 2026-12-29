#!/usr/bin/env bash
# An iOS app's first frame and memory, started two ways: `simee host-app` (the installed runtime's libraries, no simulator) and
# on a booted iPhone simulator.
#
#   scripts/bench/ios-first-frame.sh [--ios VERSION] [--simee BIN] [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# The app is ios-first-frame-app, built here: a Metal layer over the whole window with labels on it, the same file in both arms.
# It creates one iPhone 17 Pro simulator, the model and screen that host_app shows, boots it with simctl (no Simulator.app),
# waits up to 150 s until it is calm (under 25% of a core), starts the app once each way without measuring, and deletes the simulator on exit. Each
# round, for each arm in turn (the order flips every round), starts the app twice:
#   command to first frame    from just before `simee host-app` or `simctl launch` is run until the app has drawn: its labels
#                             handed over, the GPU done with the Metal layer, a pixel of it read back and right. The app takes
#                             the time itself, by the clock this script reads, so both arms end at the same line of the app.
#                             Not in it: showing the frame on a display, which only the simulator has.
#   app process to first frame  the same end, from when macOS made the app's process: without simee's or simctl's own work.
#   memory of the app process   its `footprint` 4 s after the command, the app still showing.
#   memory of all it runs on    host-app: simee, the launcher that serves the GPU, the shader compiler, the app. The simulator:
#                             launchd_sim and all under it. Mac services that simulators share aren't in it (SimRenderServer).
#   command to a picture      a second start, until a PNG with the app in it is on the disk: a `screenshot` step, with
#                             host-app's wait for a still screen and its end in it; `simctl io screenshot`s in a row.
# The simulator's boot is no part of a round: the table's note has this run's one. The simulator stays booted during host-app's
# rounds, which can only cost host-app time.
#
# host-app always runs the app in its sandbox; an answer without it ends the run.
#
# Defaults: --ios 27.2, --rounds 5, --simee this checkout's release build, made before the wait for a quiet host. --quick: one
# round. About 30 s a round after 2 to 4 minutes for the simulator.
# Judge a result with `python3 -I scripts/bench/summarize.py check <result.json>` (docs/research/bench-protocol.md).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
BENCH_ROUNDS=5
ios=27.2
while [ $# -gt 0 ]; do
  case $1 in
    --ios)
      ios=$2
      shift 2
      ;;
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
ios_env
[ "$(uname -m)" = arm64 ] || bench_skip "host_app for iOS needs an Apple silicon Mac"
runtime=com.apple.CoreSimulator.SimRuntime.iOS-${ios//./-}
grep -qF "$runtime" < <(xcrun simctl list runtimes available) || bench_skip "the iOS $ios runtime isn't installed"
simee_ready
grep -q -- --runtime < <("$BENCH_SIMEE" host-app --help 2>&1) || bench_skip "this simee's host-app takes no iOS app"
bench_start ios-first-frame
app=$("$BENCH_DIR/ios-first-frame-app/build.sh" "$BENCH_WORK") || bench_die "the test app didn't build"
simctl=$(xcrun -f simctl)

# arm NAME: one arm of a round, its lines on stdout.
arm() {
  if [ "$1" = host-app ]; then
    "$BENCH_DIR/ios-first-frame.py" host "$BENCH_SIMEE" "$app" "$ios" "$BENCH_WORK"
  else
    "$BENCH_DIR/ios-first-frame.py" sim "$simctl" "$udid" dev.simee.bench.firstframe "$BENCH_WORK"
  fi
}

ios_create "simee-bench-first-frame-$$" "iPhone 17 Pro" "$runtime"
udid=$IOS_UDID
t0=$(now)
timeout 180 "$simctl" bootstatus "$udid" -b >"$BENCH_WORK/boot.out" 2>&1 || bench_die "the simulator didn't boot: $(tail -3 "$BENCH_WORK/boot.out")"
boot=$(since "$t0" 1)
calm="not calm after 150 s"
for i in $(seq 1 15); do
  idle=$(ios_idle "$udid" 10) || bench_die "the simulator is gone"
  bench_log "the simulator uses ${idle%% *}% of a core"
  if awk -v p="${idle%% *}" 'BEGIN { exit !(p < 25) }'; then
    calm="calm after $((i * 10)) s"
    break
  fi
done
"$simctl" install "$udid" "$app" || bench_die "the app wasn't installed"
for a in host-app simulator; do
  arm "$a" >"$BENCH_WORK/first-$a.tsv" || bench_die "$a: the first start failed"
  bench_log "$a, not counted: $(tr '\t\n' '=;' <"$BENCH_WORK/first-$a.tsv")"
  ! grep -q 'failed$' "$BENCH_WORK/first-$a.tsv" || bench_die "$a: the first start failed: $(cat "$BENCH_WORK/first-$a.tsv")"
done

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  order=(host-app simulator)
  [ $((BENCH_ROUND % 2)) = 0 ] && order=(simulator host-app)
  for a in "${order[@]}"; do
    arm "$a" >"$BENCH_WORK/round.tsv" || bench_die "$a: round $BENCH_ROUND failed"
    while IFS=$'\t' read -r measure value; do bench_sample "$a" "$measure" "$value"; done <"$BENCH_WORK/round.tsv"
  done
done
bench_finish "host-app,simulator" "iPhone 17 Pro, iOS $ios. The simulator's first boot, once: $boot s; $calm."
