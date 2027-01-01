#!/usr/bin/env bash
# One-off, not for merging: lavapipe builds against each other in simee's container, in paired boots.
# Usage: lavapipe-pairs.sh OUT LIBRARY NAME=FILE... The library's place in the SDK, and each arm's driver.
# ROUNDS (4) and OFFSET (0, which arm goes first). A shared runner's numbers: to choose by, not to publish.
set -euo pipefail
out=${1:?usage: lavapipe-pairs.sh OUT LIBRARY NAME=FILE...} place=$2 emu=target/release/emu port=5560 s=emulator-5560 pid=''
shift 2
arms=("$@")
mkdir -p "$out"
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
# The guest PID's CPU in us: lavapipe's own threads, and all.
threads() {
  ash su 0 sh -c "'for t in /proc/$1/task/*; do read c <\$t/comm; read a b <\$t/schedstat; echo \$a \$c; done'" |
    awk '$2 ~ /^llvmpipe/ { r += $1 } { a += $1 } END { printf "%d %d\n", r / 1000, a / 1000 }'
}
swipes() {
  local i
  for i in $(seq "$1"); do
    ash input swipe 360 1000 360 300 250 >/dev/null
    ash input swipe 360 300 360 1000 250 >/dev/null
  done
}
scene() { # NAME PACKAGE ARM ROUND
  local app r0 a0 r1 a1 stats frames
  app=$(ash pidof "$2" | awk '{ print $1 }')
  swipes 1 # what it compiles for the first ones
  ash dumpsys gfxinfo "$2" reset >/dev/null
  read -r r0 a0 <<<"$(threads "$app")"
  swipes 6
  read -r r1 a1 <<<"$(threads "$app")"
  stats=$(ash dumpsys gfxinfo "$2")
  frames=$(awk '/^Total frames rendered: / { print $4; exit }' <<<"$stats")
  [ "${frames:-0}" -gt 30 ] && [ "$((r1 - r0))" -gt 0 ] || die "$1 drew ${frames:-no} frames"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$4" "$3" "$1" "$frames" "$((r1 - r0))" "$((a1 - a0))" \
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
profile() { # NAME PACKAGE
  local rec host
  host=$(pgrep -f "^$2\$" | head -1)
  sudo "$PERF_BIN" record -e cpu-clock -F 1999 -p "$host" -g -k mono -o "$out/perf.data" >"$out/perf-$1.log" 2>&1 &
  rec=$!
  sleep 1
  swipes 8
  sudo pkill -INT -x perf || true
  wait "$rec" || true
  sudo "$PERF_BIN" script -i "$out/perf.data" -F comm,pid,tid,ip,sym,dso 2>/dev/null | gzip >"$out/$1-samples.txt.gz"
  sudo python3 -I scripts/bench/jit-dump.py "$host" "$out/$1-samples.txt.gz" "$out/$1-code"
  sudo rm -f "$out/perf.data"
}

"$emu" -create-avd box -backend container -lcd 720x1280@320 2>/dev/null || true
lscpu >"$out/lscpu.txt"
printf 'round\tarm\tscene\tframes\traster us\tapp us\tp50/p90\n' | tee "$out/scenes.tsv"
boot() { # ARM=FILE ROUND
  local log="$out/emu-$2-${1%%=*}.txt"
  cp "${1#*=}" "$place"
  "$emu" -avd box -backend container -container-pull -wipe-data -gpu lavapipe -port "$port" >"$log" 2>&1 &
  pid=$!
  for _ in $(seq 600); do
    grep -q 'boot completed' "$log" && break
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.5
  done
  grep -q 'boot completed' "$log" || { tail -20 "$log" && die "no boot"; }
  sleep 20
  ash settings put system screen_off_timeout 1800000
  ash dumpsys SurfaceFlinger >"$out/sf.txt"
  grep -q '^GLES:.*llvmpipe' "$out/sf.txt" || die "Android doesn't draw with lavapipe"
  home
}
stop() {
  ash logcat -d -b crash >"$out/crash-$1.txt" || true
  timeout 10 adb -s "$s" emu kill >/dev/null
  wait "$pid" || true
  pid=''
}
if [ -n "${PROBE:-}" ]; then # a driver that logs what it draws: no measures
  boot "${arms[1]}" 1
  timeout 20 adb -s "$s" logcat -G 32M
  for app in "$settings" "$launcher"; do
    ash am force-stop "$app"
    sleep 2
    timeout 20 adb -s "$s" logcat -c || true
    [ "$app" = "$launcher" ] && ash input keyevent HOME || ash am start -W -n "$settings/.Settings" >/dev/null
    sleep 6
    swipes 12
    timeout 60 adb -s "$s" logcat -d -v threadtime >"$out/probe-$app.txt"
    ash dumpsys gfxinfo "$app" | grep -iE "pipeline|renderer" || true
    ash pidof "$app" | tee "$out/pid-$app.txt"
    grep -E "PROBE +[0-9t]" "$out/probe-$app.txt" | tail -30
  done
  ash pidof surfaceflinger >"$out/pid-sf.txt"
  stop probe
  exit 0
fi
n=${#arms[@]}
for round in $(seq "${ROUNDS:-4}"); do
  for i in $(seq 0 $((n - 1))); do
    a=${arms[(i + round - 1 + ${OFFSET:-0}) % n]}
    boot "$a" "$round"
    both "${a%%=*}" "$round"
    if [ "$round" = 1 ] && [ "${a%%=*}" != base ]; then
      ash am start -W -n "$settings/.Settings" >/dev/null
      sleep 5
      profile "settings-${a%%=*}" "$settings"
      ash input keyevent HOME
      sleep 3
      profile "launcher-${a%%=*}" "$launcher"
    fi
    stop "$round-${a%%=*}"
  done
done
sudo chown -R "$USER" "$out"
