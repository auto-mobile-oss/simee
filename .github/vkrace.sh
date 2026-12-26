#!/usr/bin/env bash
# vkrace.sh <kvm|soft>: runs vkrace alone and with other threads.
set -uo pipefail
arm=$1
adb="$ANDROID_HOME/platform-tools/adb -s emulator-5554"
mkdir -p out
export EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu-system-x86_64 EMU_TIMEOUT_MULTIPLIER=10
[[ $arm == soft ]] && export EMU_X86_CPU=soft
./emu -avd race -port 5554 -cores 4 -no-audio -verbose -show-kernel -logcat-output "out/vk-$arm.logcat" > "out/vk-$arm.log" 2>&1 &
emu=$!
for _ in $(seq 900); do
  grep -q 'emu: boot completed in' "out/vk-$arm.log" && break
  kill -0 $emu 2> /dev/null || { echo "emu ended"; tail -5 "out/vk-$arm.log"; exit 1; }
  sleep 1
done
grep -E "emu: guest CPU|emu: boot completed" "out/vk-$arm.log"
sleep 30
$adb push vkrace /data/local/tmp/vkrace && $adb shell chmod 755 /data/local/tmp/vkrace
for others in 0 1 3 0 1 3; do
  echo "== $arm, others $others"
  $adb shell "timeout 300 /data/local/tmp/vkrace $others 60; echo exit \$?" 2>&1 | tail -8
done
echo "== crashes"
grep -aE "Fatal signal.*vkrace|F DEBUG .*(vkrace|ResourceTracker|#0[0-6])" "out/vk-$arm.logcat" | cut -c1-200 | head -40
kill -INT $emu
wait $emu
exit 0
