#!/usr/bin/env bash
# One-off, not for merging: what lavapipe's own fast paths save when Android draws in a container, on x86-64 and arm64,
# and where its time goes. One boot; an arm is lavapipe's LP_PERF, set as a property before the framework starts again.
# Usage: lavapipe-container.sh OUT. Needs emu in target/release, adb, perf, ANDROID_HOME and ANDROID_AVD_HOME, and the
# driver with its symbols already in the SDK. ROUNDS (3) and OFFSET (0, which arm goes first).
# A shared runner's numbers: to choose by, not to publish.
set -euo pipefail
out=${1:?usage: lavapipe-container.sh OUT} emu=target/release/emu port=5560 s=emulator-5560 pid=''
mkdir -p "$out"
arms=("base " "no_solid no_solid" "no_linear no_rast_linear,no_linear" "none no_solid,no_rast_linear,no_linear,no_rect")
ash() { timeout 60 adb -s "$s" shell "$@" 2>&1 | tr -d '\r'; }
finish() {
  local status=$?
  [ "$status" = 0 ] || timeout 60 adb -s "$s" logcat -d -b all >"$out/logcat.txt" 2>&1 || true
  [ -z "$pid" ] || kill -INT "$pid" 2>/dev/null || true
}
trap finish EXIT
die() { echo "::error::$1" && exit 1; }
launcher=com.android.launcher3 settings=com.android.settings

home() { # until the launcher is in front
  local f
  for _ in $(seq 120); do
    f=$(ash dumpsys window | grep mCurrentFocus | tail -1 || true)
    [[ $f == *launcher* ]] && return
    sleep 0.5
  done
  die "no launcher: $f"
}
arm() { # FLAGS
  ash su 0 setprop debug.mesa.lp.perf "'$1'"
  [ "$(ash getprop debug.mesa.lp.perf)" = "$1" ] || die "the property isn't set"
  local was now
  was=$(ash pidof surfaceflinger)
  ash su 0 setprop ctl.restart surfaceflinger
  for _ in $(seq 60); do
    now=$(ash pidof surfaceflinger || true)
    [ -z "$now" ] || [ "$now" = "$was" ] || break
    sleep 0.5
  done
  [ "$now" != "$was" ] || die "surfaceflinger didn't start again"
  sleep 4
  home
  ash input keyevent 82 || true
  sleep 12 # what starts after the framework
}
ticks() { ash su 0 cat "/proc/$1/stat" | sed 's/^.*) //' | awk '{ print $12 + $13 }'; }
swipes() {
  local i
  for i in $(seq "$1"); do
    ash input swipe 360 1000 360 300 250 >/dev/null
    ash input swipe 360 300 360 1000 250 >/dev/null
  done
}
scene() { # NAME PACKAGE ARM ROUND
  local app sf a0 s0 a1 s1 stats frames
  app=$(ash pidof "$2" | awk '{ print $1 }') sf=$(ash pidof surfaceflinger)
  ash dumpsys gfxinfo "$2" reset >/dev/null
  a0=$(ticks "$app") s0=$(ticks "$sf")
  swipes 6
  a1=$(ticks "$app") s1=$(ticks "$sf")
  stats=$(ash dumpsys gfxinfo "$2")
  frames=$(awk '/^Total frames rendered: / { print $4; exit }' <<<"$stats")
  [ "${frames:-0}" -gt 30 ] || die "$1 drew ${frames:-no} frames"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$4" "$3" "$1" "$frames" "$(((a1 - a0) * 10))" "$(((s1 - s0) * 10))" \
    "$(sed -n 's/^\(50\|90\)th percentile: \([0-9]*\)ms.*/\2/p' <<<"$stats" | head -2 | paste -sd/ -)" | tee -a "$out/scenes.tsv"
}
both() { # ARM ROUND
  ash am force-stop "$settings"
  ash am start -W -n "$settings/.Settings" >/dev/null
  sleep 5
  scene settings "$settings" "$@"
  timeout 20 adb -s "$s" exec-out screencap -p >"$out/settings-$1.png" 2>/dev/null || true
  ash input keyevent HOME
  sleep 3
  scene launcher "$launcher" "$@"
  timeout 20 adb -s "$s" exec-out screencap -p >"$out/launcher-$1.png" 2>/dev/null || true
}
profile() { # NAME COMMAND...
  local name=$1 rec
  shift
  sudo "$PERF_BIN" record -e cpu-clock -F 999 -a -g -k mono -o "$out/perf.data" >"$out/perf-$name.log" 2>&1 &
  rec=$!
  sleep 1
  "$@"
  sudo pkill -INT -x perf || true
  wait "$rec" || true
  sudo "$PERF_BIN" report -i "$out/perf.data" --no-children -g none --stdio --percent-limit 0.1 --sort comm,dso 2>/dev/null >"$out/$name-dso.txt" || true
  sudo "$PERF_BIN" report -i "$out/perf.data" --no-children -g none --stdio --percent-limit 0.1 --sort dso,sym 2>/dev/null >"$out/$name-sym.txt" || true
  sudo "$PERF_BIN" script -i "$out/perf.data" -F comm,pid,tid,ip,sym,dso 2>/dev/null | gzip >"$out/$name-samples.txt.gz" || true
  sudo rm -f "$out/perf.data"
}

"$emu" -create-avd box -backend container -lcd 720x1280@320 2>/dev/null || true
lscpu >"$out/lscpu.txt"
"$emu" -avd box -backend container -container-pull -gpu lavapipe -port "$port" >"$out/emu.txt" 2>&1 &
pid=$!
for _ in $(seq 600); do
  grep -q 'boot completed' "$out/emu.txt" && break
  kill -0 "$pid" 2>/dev/null || break
  sleep 0.5
done
grep -q 'boot completed' "$out/emu.txt" || { tail -20 "$out/emu.txt" && die "no boot"; }
sleep 15
ash settings put system screen_off_timeout 1800000
ash dumpsys SurfaceFlinger >"$out/sf.txt"
grep '^GLES:' "$out/sf.txt" | tee "$out/gles.txt"
grep -q llvmpipe "$out/gles.txt" || die "Android doesn't draw with lavapipe"
printf 'round\tarm\tscene\tframes\tapp ms\tsurfaceflinger ms\tp50/p90\n' | tee "$out/scenes.tsv"
for round in $(seq "${ROUNDS:-3}"); do
  for i in 0 1 2 3; do
    a=${arms[(i + round - 1 + ${OFFSET:-0}) % 4]}
    arm "${a#* }"
    both "${a%% *}" "$round"
  done
done
arm ""
ash am start -W -n "$settings/.Settings" >/dev/null
sleep 5
profile settings swipes 12
ash input keyevent HOME
sleep 3
profile launcher swipes 12
head -40 "$out/settings-dso.txt" "$out/launcher-dso.txt"
