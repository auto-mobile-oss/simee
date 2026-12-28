#!/usr/bin/env bash
# What a device made from a golden does after its boot, one new device at a time (#2720):
#   scripts/ci/post-boot.sh <emu> <image directory> <output dir> <boots> [seconds]
set -euo pipefail
emu=$1 image=$2 out=$3 boots=$4 seconds=${5:-120}
here=$(dirname "$0")
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/post-boot-avd
mkdir -p "$ANDROID_AVD_HOME"
adb=$ANDROID_HOME/platform-tools/adb
create() { "$emu" -create-avd "$1" -sysdir "$image" -cores 4 -memory 2048 -lcd 720x1280@320 -require-golden; }
create first >"$out/golden.log" 2>&1
"$emu" -delete-avd first
for n in $(seq 1 "$boots"); do
  create dev >"$out/create-$n.log" 2>&1
  sync
  sleep 5
  setsid "$emu" -avd dev -port 5554 -no-window -no-audio -accel on -verbose -logcat '*:I' >"$out/boot-$n.log" 2>&1 </dev/null &
  pid=$!
  until grep -q '^emu: boot completed' "$out/boot-$n.log"; do
    kill -0 $pid
    sleep 0.05
  done
  grep '^emu: boot completed' "$out/boot-$n.log"
  timeout $((seconds + 60)) python3 -I "$here/post-boot-sample.py" record "$adb" emulator-5554 "$pid" "$seconds" "$out/sample-$n.json"
  "$adb" -s emulator-5554 logcat -d -b all >"$out/logcat-$n.txt" 2>/dev/null || true
  "$adb" -s emulator-5554 exec-out screencap -p >"$out/screen-$n.png" || true
  kill -INT $pid
  wait $pid || true
  "$emu" -delete-avd dev >/dev/null 2>&1
done
python3 -I "$here/post-boot-sample.py" report "$out"/sample-*.json | tee "$out/report.md"
