#!/usr/bin/env bash
# needs: an arm64 AVD
# Boots an AVD with simee's own arm64 CPU (EMU_ARM_CPU=interpreter, #6233), which needs no
# hypervisor, until Android's boot completes, and says which of its stages came when.
#
#   scripts/soft-arm-android.sh <emu> <avd> [seconds [emu arguments...]]
#
# Passes when emu says `boot completed` within the time. With SOFT_ARM_PS=1 it also asks the guest, every 5 minutes through adb, for
# each process's CPU time (`ps.txt`: the guest's own work, which perturbs the boot a little, so a run that times it leaves it off).
set -euo pipefail
cd "$(dirname "$0")/.."

emu=${1:?usage: soft-arm-android.sh <emu> <avd> [seconds]}
avd=${2:?usage: soft-arm-android.sh <emu> <avd> [seconds]}
limit=${3:-7200}
shift $(($# < 3 ? $# : 3))
dir=${SOFT_ARM_DIR:-$PWD/target/soft-arm-boot}
mkdir -p "$dir"
log=$dir/android.log
# The guest's logcat, which says what system_server does between zygote and `boot completed`: the kernel's log has nothing of it.
logcat=$dir/logcat.txt

EMU_ARM_CPU=interpreter "$emu" -avd "$avd" -port 5580 -no-window -no-audio -no-snapshot -verbose -show-kernel \
  -logcat 'SystemServerTiming:D *:I' -logcat-output "$logcat" "$@" >"$log" 2>&1 &
pid=$!
echo "soft-arm-android: pid $pid, up to $limit s, log $log"
start=$SECONDS
ps_file=$dir/ps.txt
: >"$ps_file"
if [ "${SOFT_ARM_PS:-}" = 1 ]; then
  adb=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}/platform-tools/adb
  (
    while kill -0 "$pid" 2>/dev/null; do
      sleep 300
      echo "--- $((SECONDS - start)) s" >>"$ps_file"
      timeout 240 "$adb" -s emulator-5580 shell 'ps -A -o TIME,PID,NAME' >>"$ps_file" 2>&1 || true
    done
  ) &
  sampler=$!
fi
done_line='emu: boot completed'
while kill -0 "$pid" 2>/dev/null && ! grep -aq "$done_line" "$log" && [ $((SECONDS - start)) -lt "$limit" ]; do sleep 10; done
ran=$((SECONDS - start))
[ -z "${sampler:-}" ] || kill "$sampler" 2>/dev/null || true
kill -INT "$pid" 2>/dev/null || echo "soft-arm-android: emu had already exited"
wait "$pid" 2>/dev/null || true
echo "soft-arm-android: ran $ran s"
# Of each vCPU's running counts, the last.
grep -aE "starting service '(zygote|surfaceflinger|bootanim)'|software CPU: |native user code: |map blob|$done_line" "$log" |
  awk '/software CPU: vcpu[0-9]+: interrupts/ { next }
    match($0, /(software CPU|native user code): vcpu[0-9]+:/) { last[substr($0, RSTART, RLENGTH)] = $0; next }
    { print }
    END { for (of in last) print last[of] }' | cut -c1-600
# When each phase of the boot came, by the guest's clock.
python3 -I scripts/soft-arm-phases.py "$logcat" "$ps_file" || true
tail -20 "$log" | cut -c1-200
grep -aq "$done_line" "$log"
