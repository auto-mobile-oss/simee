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

# shellcheck disable=SC2086 # Words of their own.
EMU_ARM_CPU=interpreter "$emu" -avd "$avd" -port 5580 -no-window -no-audio -no-snapshot -verbose -show-kernel ${SOFT_ARM_EMU_ARGS:-} >"$log" 2>&1 &
pid=$!
echo "soft-arm-android: pid $pid, up to $limit s, log $log"
start=$SECONDS
done_line='emu: boot completed'
stalls=0
while kill -0 "$pid" 2>/dev/null && ! grep -aq "$done_line" "$log" && [ $((SECONDS - start)) -lt "$limit" ]; do
    sleep 10
    # DIAGNOSTIC (#6233): the host's side of a guest that stalls.
    if grep -aq 'detected stalls on CPUs' "$log"; then
        stalls=$((stalls + 1))
        if [ "$stalls" = 1 ] || [ "$stalls" = 30 ]; then
            sudo gdb -p "$pid" -batch -ex 'set pagination off' -ex 'thread apply all bt 25' >"$dir/threads-$stalls.txt" 2>&1 || true
            ps -L -p "$pid" -o tid,comm,time,pcpu,stat,wchan:30 >"$dir/cpu-$stalls.txt" || true
        fi
        [ "$stalls" -lt 90 ] || break
    fi
done
ran=$((SECONDS - start))
kill -INT "$pid" 2>/dev/null || echo "soft-arm-android: emu had already exited"
wait "$pid" 2>/dev/null || true
echo "soft-arm-android: ran $ran s"
grep -aE "starting service '(zygote|surfaceflinger|bootanim)'|software CPU: |native user code: |map blob|$done_line" "$log" | awk '/software CPU:/ { cpu = $0; next } /native user code:/ { native = $0; next } { print } END { print cpu; print native }' | cut -c1-600
tail -20 "$log" | cut -c1-200
grep -aq "$done_line" "$log"
