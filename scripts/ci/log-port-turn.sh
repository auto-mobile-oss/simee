#!/usr/bin/env bash
# Whether emu follows a turn of the guest, which it reads from the guest's log: <emu> <api> <tag> <output dir>
set -uo pipefail
emu=$1 api=$2 tag=$3 out=$4
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/avd
mkdir -p "$ANDROID_AVD_HOME"
adb="timeout 30 $ANDROID_HOME/platform-tools/adb -s emulator-5554"
"$emu" -provision "$api" -tag "$tag" -abi x86_64 >"$out/provision.log" 2>&1 || exit 1
"$emu" -provision-renderer >/dev/null 2>&1
image=$(find "$ANDROID_HOME/system-images" -name system.img -printf '%h\n' | head -1)
"$emu" -create-avd dev -sysdir "$image" -cores 4 -no-golden >"$out/create.log" 2>&1
for way in stock port; do
  EMU_GUEST_LOG=$way setsid "$emu" -avd dev -port 5554 -no-window -no-audio -no-boot-anim -verbose -logcat '*:I' -logcat-output "$out/$way.txt" >"$out/$way.log" 2>&1 </dev/null &
  pid=$!
  for _ in $(seq 1500); do
    grep -q '^emu: boot completed' "$out/$way.log" && break
    kill -0 $pid 2>/dev/null || break
    sleep 0.2
  done
  timeout 90 "$ANDROID_HOME/platform-tools/adb" -s emulator-5554 wait-for-device
  sleep 20
  $adb shell am start -W -a android.settings.SETTINGS >/dev/null 2>&1
  sleep 5
  for turn in 1 2 3 0 1 0; do
    $adb shell cmd window user-rotation lock $turn >/dev/null 2>&1
    sleep 4
    guest=$($adb shell dumpsys window displays | grep -o 'mRotation=[A-Z_0-9]*\|mCurrentRotation=[A-Z_0-9]*' | head -1 | tr -d '\r')
    echo "$api $tag $way: turn to $turn, guest $guest, emu $($adb emu rotation 2>&1 | head -1 | tr -d '\r')"
  done
  kill -INT $pid
  wait $pid
done | tee "$out/report.txt"
