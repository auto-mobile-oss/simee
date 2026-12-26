#!/usr/bin/env bash
# proxy-race.sh <kvm|soft> <rounds> <seconds>: makes proxy classes while the collector runs, and prints what the collector said.
set -uo pipefail
arm=$1 rounds=$2 seconds=$3
adb="$ANDROID_HOME/platform-tools/adb -s emulator-5554"
mkdir -p out
export EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu-system-x86_64 EMU_TIMEOUT_MULTIPLIER=10
[[ $arm == soft ]] && export EMU_X86_CPU=soft
./emu -avd race -port 5554 -cores 4 -no-audio -verbose -show-kernel -logcat-output "out/$arm.logcat" > "out/$arm.log" 2>&1 &
emu=$!
for _ in $(seq 900); do
  grep -q 'emu: boot completed in' "out/$arm.log" && break
  kill -0 $emu 2> /dev/null || { echo "emu ended"; tail -5 "out/$arm.log"; exit 1; }
  sleep 1
done
grep -E "emu: guest CPU|emu: boot completed" "out/$arm.log"
grep -c "simee's own x86-64 CPU, not KVM" "out/$arm.log"
sleep 30
$adb push dex/classes.dex /data/local/tmp/race.dex
$adb shell getprop ro.build.fingerprint
for round in $(seq "$rounds"); do
  for of in Two Three Long4 More None; do
    echo "== $arm round $round $of"
    $adb shell "CLASSPATH=/data/local/tmp/race.dex timeout $((seconds * 4)) app_process /system/bin ProxyRace $of 12 $seconds" 2>&1 | tail -3
  done
done
sleep 20
echo "== what the collector said on $arm"
grep -aE "GC tried to mark invalid|Fatal signal .*(HeapTask|ProxyRace|main|Signal|Thread-)" "out/$arm.logcat" | cut -c1-200 | sort | uniq -c | sort -rn | head -60
echo "== frames"
grep -aE "F DEBUG .*(#0[0-9]|Cmdline|Abort message)" "out/$arm.logcat" | grep -aE "Cmdline|Abort|VisitRoots|CreateProxy|MarkCompact::Mark" | cut -c1-220 | head -80
kill -INT $emu
wait $emu
exit 0
