#!/usr/bin/env bash
# both.sh: maprace with one other thread on 4 vCPUs, by turns on KVM and on simee's own CPU, on this one host. The times are fixed, so that
# when a side stops has nothing to do with what it counted.
set -uo pipefail
adb="$ANDROID_HOME/platform-tools/adb -s emulator-5554"
mkdir -p out
export EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu-system-x86_64 EMU_TIMEOUT_MULTIPLIER=10
grep -m1 'model name' /proc/cpuinfo
turn() {
  local arm=$1 turn=$2 times=$3 log=out/$1-$2.log emu
  if [[ $arm == soft ]]; then export EMU_X86_CPU=soft; else unset EMU_X86_CPU; fi
  ./emu -avd race -port 5554 -cores 4 -no-audio -verbose -show-kernel > "$log" 2>&1 &
  emu=$!
  for _ in $(seq 900); do
    grep -q 'emu: boot completed in' "$log" && break
    kill -0 $emu 2> /dev/null || { echo "emu ended"; tail -5 "$log"; return; }
    sleep 1
  done
  echo "== $arm turn $turn: $(grep -m1 'emu: guest CPU' "$log")"
  sleep 30
  for program in vkrace maprace; do $adb push $program /data/local/tmp/$program > /dev/null && $adb shell chmod 755 /data/local/tmp/$program; done
  # Alone it must miss nothing.
  $adb shell "timeout 60 /data/local/tmp/maprace 0 10" 2>&1 | grep MAPRACE | sed "s/^/$arm /"
  for _ in $(seq "$times"); do
    $adb shell "timeout 60 /data/local/tmp/maprace 1 15; echo exit \$?" 2>&1 | grep -E "MAPRACE|exit" | sed "s/^/$arm /"
  done
  kill -INT $emu
  wait $emu
}
for n in 1 2 3; do
  turn kvm $n 12
  turn soft $n 12
done
exit 0
