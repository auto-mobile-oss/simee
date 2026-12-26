#!/usr/bin/env bash
# proxy-race.sh <kvm|soft> <rounds> <seconds>: makes proxy classes while the collector runs, and prints what the collector said.
set -uo pipefail
arm=$1 rounds=$2 seconds=$3
adb="$ANDROID_HOME/platform-tools/adb -s emulator-5554"
mkdir -p out
export EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu-system-x86_64 EMU_TIMEOUT_MULTIPLIER=10
[[ $arm == soft ]] && export EMU_X86_CPU=soft
./emu -avd race -port 5554 -cores 4 -no-audio -verbose -show-kernel > "out/$arm.log" 2>&1 &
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
$adb logcat -G 16M
for round in $(seq "$rounds"); do
  for of in Two Three Long4 More None; do
    one=out/$arm-$round-$of
    $adb logcat -b all -c
    $adb logcat -b all > "$one.logcat" &
    log=$!
    began=$SECONDS
    # The exit code is the program's, or 124 for one that hangs.
    $adb shell "CLASSPATH=/data/local/tmp/race.dex timeout $((seconds * 4)) app_process /system/bin ProxyRace $of 12 $seconds; echo EXIT \$?" > "$one.txt" 2>&1
    took=$((SECONDS - began))
    sleep 8
    kill $log
    wait $log 2> /dev/null
    echo "== $arm round $round $of: $took s, $(grep -a '^EXIT' "$one.txt" || echo 'adb ended'), $(grep -a '^DONE' "$one.txt" || echo 'no DONE'), $(wc -l < "$one.logcat") lines of log"
    grep -aq '^DONE' "$one.txt" || {
      tail -3 "$one.txt"
      grep -aE "GC tried to mark|Fatal signal|Abort message|lowmemorykiller: Kill|Out of memory|OutOfMemoryError|crash_dump.*(fail|error)|F DEBUG .*(Cmdline|#0[0-9] pc)" "$one.logcat" | cut -c1-230 | head -24
    }
  done
done
kill -INT $emu
wait $emu
exit 0
