#!/usr/bin/env bash
# needs: an arm64 AVD
# Boots an AVD with simee's own arm64 CPU (EMU_ARM_CPU=interpreter, #6233), which needs no
# hypervisor, until Android's boot completes, and says which of its stages came when.
#
#   scripts/soft-arm-android.sh <emu> <avd> [seconds]
#
# Passes when emu says `boot completed` within the time.
set -euo pipefail
cd "$(dirname "$0")/.."

emu=${1:?usage: soft-arm-android.sh <emu> <avd> [seconds]}
avd=${2:?usage: soft-arm-android.sh <emu> <avd> [seconds]}
limit=${3:-7200}
dir=${SOFT_ARM_DIR:-$PWD/target/soft-arm-boot}
mkdir -p "$dir"
log=$dir/android.log
# The guest's logcat, which says what system_server does between zygote and `boot completed`: the kernel's log has nothing of it.
logcat=$dir/logcat.txt

EMU_ARM_CPU=interpreter "$emu" -avd "$avd" -port 5580 -no-window -no-audio -no-snapshot -verbose -show-kernel \
  -logcat 'SystemServerTiming:D *:I' -logcat-output "$logcat" >"$log" 2>&1 &
pid=$!
echo "soft-arm-android: pid $pid, up to $limit s, log $log"
start=$SECONDS
done_line='emu: boot completed'
while kill -0 "$pid" 2>/dev/null && ! grep -aq "$done_line" "$log" && [ $((SECONDS - start)) -lt "$limit" ]; do sleep 10; done
ran=$((SECONDS - start))
kill -INT "$pid" 2>/dev/null || echo "soft-arm-android: emu had already exited"
wait "$pid" 2>/dev/null || true
echo "soft-arm-android: ran $ran s"
grep -aE "starting service '(zygote|surfaceflinger|bootanim)'|software CPU: |native user code: |map blob|$done_line" "$log" | awk '/software CPU:/ { cpu = $0; next } /native user code:/ { native = $0; next } { print } END { print cpu; print native }' | cut -c1-600
# Each phase of system_server's start, by the guest's clock: its own timing lines (a phase that took 10 s or more) and its start-up markers.
grep -aE "SystemServerTiming.*took to complete: [0-9]{5,}ms|Entered the Android system server|Starting phase|Making services ready|Finish boot|Enabling boot|bootanim|PackageManager.*(scan|Finished|dexopt|Optimizing)|artd|odrefresh" "$logcat" 2>/dev/null | cut -c1-240 | head -300 || true
tail -20 "$log" | cut -c1-200
grep -aq "$done_line" "$log"
