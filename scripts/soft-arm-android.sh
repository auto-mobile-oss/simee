#!/usr/bin/env bash
# needs: an arm64 AVD
# Boots an AVD with simee's own arm64 CPU (EMU_ARM_CPU=interpreter, #6233), which needs no
# hypervisor, until Android's boot completes, and says which of its stages came when.
#
#   scripts/soft-arm-android.sh <emu> <avd> [seconds [emu arguments...]]
#
# Passes when emu says `boot completed` within the time. With EMU_ARM_SAMPLE=<file> emu samples
# what its interpreter runs, and once booted the guest's symbols are read into the log's directory
# for scripts/soft-arm-profile.py, by the simee named in SIMEE_BIN with its own adb client.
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

# SOFT_ARM_SHOW_KERNEL=0 leaves out `-show-kernel`: the console then carries only errors, as a user's boot does (the guest's
# own log lines in android.log are then the kernel's alone, not init's).
show_kernel=-show-kernel
[ "${SOFT_ARM_SHOW_KERNEL:-1}" = 0 ] && show_kernel=
# shellcheck disable=SC2086
EMU_ARM_CPU=interpreter "$emu" -avd "$avd" -port 5580 -no-window -no-audio -no-snapshot -verbose $show_kernel \
  -logcat 'SystemServerTiming:D *:I' -logcat-output "$logcat" "$@" >"$log" 2>&1 &
pid=$!
echo "soft-arm-android: pid $pid, up to $limit s, log $log"
start=$SECONDS
# SOFT_ARM_PERF=1: where the whole host's time goes, by symbol (Linux with perf; translated code and the
# guest's own native code show as addresses in no file).
perf_pid=
if [ "${SOFT_ARM_PERF:-0}" = 1 ] && command -v perf >/dev/null; then
  perf record -a -e cpu-clock -F 99 -o "$dir/perf.data" >"$dir/perf.log" 2>&1 &
  perf_pid=$!
fi
done_line='emu: boot completed'
while kill -0 "$pid" 2>/dev/null && ! grep -aq "$done_line" "$log" && [ $((SECONDS - start)) -lt "$limit" ]; do sleep 5; done
ran=$((SECONDS - start))
# What the emulator holds of the host's memory (resident now, and its peak), at `boot completed` and after the apps.
memory() { echo "soft-arm-android: host memory $1: $(grep -E '^(VmRSS|VmHWM):' "/proc/$pid/status" 2>/dev/null | tr -s ' \t\n' ' ')"; }
memory "at boot"
# Symbols are this boot's (the kernel's addresses are random), so they are read before it ends.
if [ -n "${EMU_ARM_SAMPLE:-}" ] && grep -aq "$done_line" "$log"; then
  # The output of a root shell line in the guest, which takes minutes on this CPU.
  guest() {
    local params
    # `su` as the program, not `root`: the check for root that goes with it allows 10 s, too few here.
    params=$(python3 -I -c 'import json, sys; print(json.dumps({"device": sys.argv[1], "program": "su",
"args": ["0", "sh", "-c", sys.argv[2]], "timeout_s": 1800, "max_bytes": 1 << 26}))' "$avd" "$1")
    SIMEE_ADB=native SIMEE_IN_PROCESS=1 "${SIMEE_BIN:?}" call exec "$params" |
      python3 -I -c 'import json, sys; r = json.load(sys.stdin); sys.stdout.write(r["stdout"]); sys.exit(r.get("truncated", False))'
  }
  for _ in 1 2 3 4 5; do
    guest 'echo 0 > /proc/sys/kernel/kptr_restrict; cat /proc/kallsyms' >"$dir/kallsyms" && break
    sleep 60
  done
  guest 'cat /proc/modules' >"$dir/modules" || echo "soft-arm-android: no module list"
  guest 'cat /proc/cmdline' >"$dir/cmdline" || echo "soft-arm-android: no command line"
  guest 'zcat /proc/config.gz' >"$dir/config" || echo "soft-arm-android: no kernel config"
  echo "soft-arm-android: $(wc -l <"$dir/kallsyms") symbols, after $((SECONDS - start)) s"
fi
# Where the host's time went, by symbol, of what `perf record` wrote to "$1".
perf_stop() {
  [ -n "$perf_pid" ] || return 0
  kill -INT "$perf_pid" 2>/dev/null || echo "soft-arm-android: perf had already exited"
  wait "$perf_pid" || echo "soft-arm-android: perf failed: $(tail -1 "$dir/perf.log")"
  perf_pid=
  {
    perf report -i "$dir/$1.data" --no-children --sort comm,dso 2>/dev/null | head -60
    perf report -i "$dir/$1.data" --no-children --sort dso,sym 2>/dev/null | head -150
    # The hot instructions of the translator's loop, by share of the function's samples.
    for symbol in execute find; do
      echo "== annotate $symbol"
      perf annotate -i "$dir/$1.data" --stdio -s "<simee_emu_a64run::Translator>::$symbol" 2>/dev/null | awk '$1 + 0 >= 0.8' | head -60
    done
  } >"$dir/$1.txt" || true
  rm -f "$dir/$1.data"
}
# SOFT_ARM_APPS=<app-work>: once booted, what apps do (scripts/soft-arm-apps.sh), with its own host profile.
if [ -n "${SOFT_ARM_APPS:-}" ] && grep -aq "$done_line" "$log"; then
  perf_boot=$perf_pid
  perf_stop perf
  if [ -n "$perf_boot" ]; then
    perf record -a -e cpu-clock -F 49 -o "$dir/perf-apps.data" >"$dir/perf.log" 2>&1 &
    perf_pid=$!
  fi
  EMU_LOG=$log timeout "${SOFT_ARM_APPS_SECONDS:-7200}" scripts/soft-arm-apps.sh emulator-5580 "$SOFT_ARM_APPS" "$dir" ||
    echo "soft-arm-android: the apps run failed or timed out: status $?"
  kill -0 "$pid" 2>/dev/null || echo "soft-arm-android: emu exited during the apps run"
  perf_stop perf-apps
  memory "after the apps"
fi
# SOFT_ARM_PS=1 (with adb): what each process of the guest has used of the CPU since boot, and the guest's split of CPU time
# (/proc/stat), right after `boot completed`, in $dir/ps.txt: where the guest's work of this boot was done.
if [ "${SOFT_ARM_PS:-0}" = 1 ] && grep -aq "$done_line" "$log"; then
  adb=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}/platform-tools/adb
  if [ -x "$adb" ]; then
    timeout 900 "$adb" -s emulator-5580 wait-for-device shell 'head -1 /proc/stat; ps -A -o TIME,PID,PPID,NAME' </dev/null >"$dir/ps.txt" 2>&1 ||
      echo "soft-arm-android: no process list"
  fi
fi
# SOFT_ARM_SETTLE=<s> lets the guest go on that long after `boot completed` (its background work); SOFT_ARM_POWEROFF=1 then
# has the guest shut itself down (`adb shell reboot -p`: it syncs and unmounts /data), so the next boot of these disks, or a
# clone of them, starts from a clean shutdown as a golden's does (docs/farm-android.md); emu stops when the guest powers off.
if [ "${SOFT_ARM_POWEROFF:-0}" = 1 ] && grep -aq "$done_line" "$log"; then
  sleep "${SOFT_ARM_SETTLE:-0}"
  adb=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}/platform-tools/adb
  off=$SECONDS
  if [ -x "$adb" ] && timeout 1200 "$adb" -s emulator-5580 shell reboot -p </dev/null; then
    while kill -0 "$pid" 2>/dev/null && [ $((SECONDS - off)) -lt 1200 ]; do sleep 2; done
    echo "soft-arm-android: powered off after $((SECONDS - off)) s"
  else
    echo "soft-arm-android: no clean power off (no adb, or it failed)"
  fi
fi
kill -INT "$pid" 2>/dev/null || echo "soft-arm-android: emu had already exited"
wait "$pid" 2>/dev/null || true
echo "soft-arm-android: ran $ran s"
perf_stop perf
# Of each vCPU's running counts, the last.
grep -aE "starting service '(zygote|surfaceflinger|bootanim)'|software CPU: |native user code: |native invalidations: |translator: |map blob|$done_line" "$log" |
  awk '/software CPU: vcpu[0-9]+: interrupts/ { next }
    match($0, /(software CPU|native user code|native invalidations|translator): vcpu[0-9]+:/) { last[substr($0, RSTART, RLENGTH)] = $0; next }
    { print }
    END { for (of in last) print last[of] }' | cut -c1-900
# When each phase of the boot came, by the guest's clock.
python3 -I scripts/soft-arm-phases.py "$logcat" || true
tail -20 "$log" | cut -c1-200
grep -aq "$done_line" "$log"
