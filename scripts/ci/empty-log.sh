#!/usr/bin/env bash
# Whether emu's log file and `adb logcat` have an image's log: <emu> <api> <tag> <output dir>
set -uo pipefail
emu=$1 api=$2 tag=$3 out=$4
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/avd
mkdir -p "$ANDROID_AVD_HOME"
adb="timeout 30 $ANDROID_HOME/platform-tools/adb -s emulator-5554"
"$emu" -provision "$api" -tag "$tag" -abi x86_64 >"$out/provision.log" 2>&1 || {
  tail -3 "$out/provision.log"
  exit 1
}
"$emu" -provision-renderer >/dev/null 2>&1
image=$(find "$ANDROID_HOME/system-images" -name system.img -printf '%h\n' | head -1)
"$emu" -create-avd dev -sysdir "$image" -no-golden >"$out/create.log" 2>&1
setsid "$emu" -avd dev -port 5554 -no-window -no-audio -no-boot-anim -show-kernel -verbose -logcat '*:I' -logcat-output "$out/logcat.txt" >"$out/emu.log" 2>&1 </dev/null &
pid=$!
for _ in $(seq 1500); do
  grep -aq 'emu: boot completed' "$out/emu.log" && break
  kill -0 $pid 2>/dev/null || break
  sleep 0.2
done
timeout 90 "$ANDROID_HOME/platform-tools/adb" -s emulator-5554 wait-for-device
sleep 15
{
  echo "== $api $tag: $(grep -ao 'boot completed in.*' "$out/emu.log")"
  echo "adb state: $($adb get-state 2>&1)"
  echo "build: $($adb shell getprop ro.build.type) $($adb shell getprop ro.build.fingerprint)"
  echo "emu's file: $(cat "$out"/logcat.txt* 2>/dev/null | wc -l) lines"
  echo "adb logcat -d: $($adb logcat -d 2>&1 | wc -l) lines"
  echo "service: [$($adb shell getprop init.svc.goldfish-logcat)] filter [$($adb shell getprop ro.boot.logcat)]"
  $adb shell 'ps -AZ | grep -w logcat'
  $adb shell cmd window user-rotation lock 1
  sleep 4
  echo "console rotation after a turn: $($adb emu rotation 2>&1 | head -1)"
  $adb shell ls -lZ /system/bin/logcat /dev/hvc1
  grep -a "goldfish-logcat\|logpersist" "$out/emu.log" | head -12
} 2>&1 | tr -d '\r' | cut -c1-400 | tee "$out/report.txt"
kill -INT $pid
wait $pid
true
