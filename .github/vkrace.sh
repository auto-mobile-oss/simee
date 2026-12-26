#!/usr/bin/env bash
# steal.sh: vkrace on a KVM guest whose 4 vCPU threads have all host CPUs, then two, then one, twice over.
set -uo pipefail
adb="$ANDROID_HOME/platform-tools/adb -s emulator-5554"
mkdir -p out
export EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu-system-x86_64 EMU_TIMEOUT_MULTIPLIER=10
./emu -avd race -port 5554 -cores 4 -no-audio -verbose -show-kernel -logcat-output out/steal.logcat > out/steal.log 2>&1 &
emu=$!
for _ in $(seq 900); do
  grep -q 'emu: boot completed in' out/steal.log && break
  kill -0 $emu 2> /dev/null || { echo "emu ended"; tail -5 out/steal.log; exit 1; }
  sleep 1
done
grep -E "emu: guest CPU|emu: boot completed" out/steal.log
sleep 30
$adb push vkrace /data/local/tmp/vkrace && $adb shell chmod 755 /data/local/tmp/vkrace
vcpus() { grep -l '^vcpu[0-9]' /proc/$emu/task/*/comm | cut -d/ -f5; }
# How often the host took a vCPU's thread off its CPU.
switched() { for t in $(vcpus); do awk '/^nonvoluntary/ {print $2}' "/proc/$emu/task/$t/status"; done | awk '{n += $1} END {print n}'; }
echo "vCPU threads: $(vcpus | wc -l), host CPUs: $(nproc)"
for _ in 1 2; do
  for cpus in 0-3 0-1 0; do
    for t in $(vcpus); do taskset -pc "$cpus" "$t" > /dev/null || echo "taskset failed"; done
    for others in 0 1 3; do
      before=$(switched)
      echo "== host CPUs $cpus, others $others"
      $adb shell "timeout 400 /data/local/tmp/vkrace $others 90; echo exit \$?" 2>&1 | grep -E "thread 0|SETUP|exit"
      echo "switched $(($(switched) - before))"
    done
  done
done
kill -INT $emu
wait $emu
exit 0
