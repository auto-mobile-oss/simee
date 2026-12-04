#!/usr/bin/env bash
# What `ui_updates` costs the Compose app it measures, on an AVD booted by emu: the app's CPU and
# frame time with the source off, recording and after its window, and the call's own wall time
# beyond its window, for the Compose trace source and the JVMTI inspector source (#1241).
#
#   scripts/bench/ui-updates-android.sh [--apk FILE] [--package NAME] [--image DIR] [--window S]
#                                       [--settle S] [--port N] [--dry-run] [--rounds N] [--quick]
#                                       [--out DIR]
#
# The app is docs/research/compose-trace/sample's, a debuggable build (the inspector needs one) of
# the `traced` flavor (so the trace source names composables), started with `--es mode anim`: the
# animated box recomposes every frame, no taps needed. --apk names a built APK (build it with
# `cd docs/research/compose-trace/sample && gradle assemble`); without it the script looks for
# app/build/outputs/apk/traced/debug/*.apk there. --package is the APK's application id (default
# dev.simee.composesample.traced.debug). One AVD (phone 1080x2400@420, 4 vCPUs, 2 GB), created and
# deleted by the run, booted once uncounted, then once per round.
# Each round runs three arms in order, each from a force-stopped app that settles --settle s (10):
#   off        the app alone, measured --window s (15)
#   trace      one `ui_updates {source: "trace"}` call of --window s, measured across the call, then
#              --window s more with nothing recording ("after")
#   inspector  the same with `source: "inspector"`
# Per arm: the app's CPU (guest /proc/<pid>/stat, user + system, as a % of a core over the interval;
# the tracer's own processes, perfetto, are not the app's), the app's frame time p50, p90 and p99 and
# janky frames (dumpsys gfxinfo over the interval), and for each source the call's extra wall time
# beyond its window. The trace bytes per second are not measured here: the Android result carries
# no capture size (iOS does).
# --dry-run prints the plan and exits: no gate, no build, no AVD.
# --quick: one round, --window 8, --settle 5.
# Reproduces docs/benchmarks.md "UI updates: what the source costs the app", Android.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
apk=""
pkg=dev.simee.composesample.traced.debug
image=""
window=""
settle=""
port=5730
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --apk)
      apk=$2
      shift 2
      ;;
    --package)
      pkg=$2
      shift 2
      ;;
    --image)
      image=$2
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
    --port)
      port=$2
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
for v in window settle port; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a number" ;; *) ;; esac
done
[ "$window" -ge 1 ] || bench_die "--window needs at least 1 second"
[ "$window" -le 120 ] || bench_die "--window is at most 120 s (the trace source's limit)"
[ "$port" -ge 5700 ] || bench_die "--port $port: benchmarks use ports 5700 and up"
bench_refuse_protected_port "$port"
sample_dir=$BENCH_REPO/docs/research/compose-trace/sample
if [ -z "$image" ]; then
  if [ "$(uname -m)" = x86_64 ]; then image=system-images/android-36/default/x86_64; else image=system-images/android-36/google_apis/arm64-v8a; fi
fi

if [ "$dry" = 1 ]; then
  cat <<PLAN
ui-updates-android.sh plan (dry run: nothing is built, created or booted)
  image         $image
  AVD           bench-uiupd-<pid>: emu -create-avd -no-golden -cores 4 -memory 2048 -lcd 1080x2400@420
  port          console $port, adb $((port + 1))
  app           ${apk:-$sample_dir/app/build/outputs/apk/traced/debug/*.apk}, package $pkg, --es mode anim
  rounds        $BENCH_ROUNDS
  per round     arms off, trace, inspector, each: force-stopped start, ${settle} s settle, ${window} s measured
  arm off       the app alone
  arm trace     one ui_updates {source: trace, duration_s: $window} call, measured across it, then ${window} s after
  arm inspector the same with source inspector
  measures      app CPU (% of a core, guest /proc), frame time p50/p90/p99 and janky % (gfxinfo), call wall minus window
  quiet gate    $([ "$BENCH_QUIET_GATE" = 1 ] && echo "on (scripts/bench/quiet.sh)" || echo "off (--no-quiet-gate): a smoke run, not publishable")
  result        ${BENCH_OUT:-bench/results}/ui-updates-android-<time>.json and its .host.json
  check         python3 -I scripts/bench/summarize.py check <result.json>
PLAN
  exit 0
fi

android_env
image_dir "$image"
if [ -z "$apk" ]; then
  apk=$(find "$sample_dir/app/build/outputs/apk/traced/debug" -name '*.apk' 2>/dev/null | head -1)
fi
if [ -z "$apk" ] || [ ! -f "$apk" ]; then bench_skip "no sample APK (cd docs/research/compose-trace/sample && gradle assemble, or --apk FILE)"; fi
android_port "$port"
bench_start ui-updates-android
emu_ready
simee_ready
serial="emulator-$port"
avd="bench-uiupd-$$"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 1080x2400@420
android_boot emu "$avd" "$port" "$BENCH_WORK/boot.log" || bench_die "$avd didn't boot"
bench_log "first boot ${BOOT_S}s (not counted)"
adb() { "$BENCH_ADB" -s "$serial" "$@"; }
adb install -r "$apk" >/dev/null || bench_die "installing $apk failed"
sock_dir
sock="$SOCK_DIR/s.sock"
serve_start "$BENCH_SIMEE" "$sock"
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# The app's user + system CPU seconds, from the guest's /proc.
guest_cpu() {
  adb shell cat "/proc/$1/stat" 2>/dev/null | tr -d '\r' | sed 's/^.*) //' | awk '{ printf "%.2f\n", ($12 + $13) / 100 }'
}
# gfxinfo's summary since the last reset, as "janky_pct=.. p50=.. p90=.. p99=..".
gfx() {
  adb shell dumpsys gfxinfo "$pkg" "$@" 2>/dev/null | tr -d '\r' | awk '
    /^Janky frames:/ { gsub(/[()%]/, "", $4); j = $4 }
    /^50th percentile:/ { p50 = $3 + 0 }
    /^90th percentile:/ { p90 = $3 + 0 }
    /^99th percentile:/ { p99 = $3 + 0 }
    END { printf "janky_pct=%s p50=%s p90=%s p99=%s\n", j, p50, p90, p99 }'
}
start_app() {
  adb shell am force-stop "$pkg"
  adb shell am start -W -n "$pkg/dev.simee.composesample.MainActivity" --es mode anim >/dev/null 2>&1 || return 1
  APP_PID=$(adb shell pidof "$pkg" | tr -d '\r')
  [ -n "$APP_PID" ] || return 1
  sleep "$settle"
}
begin() { # resets the frame stats and takes the starting CPU and time
  gfx reset >/dev/null
  cpu0=$(guest_cpu "$APP_PID")
  t0=$(now)
}
report() { # label
  local cpu1 t1 dt g
  cpu1=$(guest_cpu "$APP_PID")
  t1=$(now)
  g=$(gfx)
  dt=$(awk -v a="$t1" -v b="$t0" 'BEGIN { print a - b }')
  bench_sample "$1" "app CPU, % of a core" "$(awk -v c1="$cpu1" -v c0="$cpu0" -v d="$dt" 'BEGIN { printf "%.2f", 100 * (c1 - c0) / d }')"
  bench_sample "$1" "frame time p50, ms" "$(field p50 "$g")"
  bench_sample "$1" "frame time p90, ms" "$(field p90 "$g")"
  bench_sample "$1" "frame time p99, ms" "$(field p99 "$g")"
  bench_sample "$1" "janky frames, %" "$(field janky_pct "$g")"
}
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for arm in off trace inspector; do
    if ! start_app; then
      bench_sample "$arm" "app CPU, % of a core" "no-start"
      continue
    fi
    begin
    if [ "$arm" = off ]; then
      sleep "$window"
      report off
      continue
    fi
    line=$(python3 -I "$BENCH_DIR/ui-updates-call.py" "$sock" "$avd" "$pkg" "$arm" "$window") ||
      {
        bench_sample "$arm" "ui_updates call extra wall, ms" "failed"
        continue
      }
    bench_log "$arm: $line"
    report "$arm recording"
    bench_sample "$arm" "ui_updates call extra wall, ms" "$(field call_extra_ms "$line")"
    begin
    sleep "$window"
    report "$arm after"
  done
done
adb shell am force-stop "$pkg"
android_stop "$BOOT_PID" "$port"
bench_finish "off,trace recording,trace after,inspector recording,inspector after" "AVD $image ($AVD_MODE), 4 vCPUs, sample app $pkg --es mode anim, ${settle} s settle, ${window} s windows. CPU from the guest's /proc, frame time from dumpsys gfxinfo."
