#!/usr/bin/env bash
# The whole-system profiler on simee's own x86 board on KVM (`EMU_X86_BOARD=native`, #4825).
#
#   scripts/ci/x86-native-profile.sh <emu> <adb> <avd> <output dir>
#
# Boots the AVD (a userdebug image: the kernel's symbols need root), keeps one vCPU busy in the
# kernel (`dd` from /dev/zero) and profiles for 5 s at 1 kHz. Fails unless every vCPU answers nearly
# every round, the hot kernel stacks reach the system call's entry, and idle vCPUs are seen idle.
# Then measures what profiling costs the same `dd`.
set -euo pipefail
emu=${1:?emu} adb_bin=${2:?adb} avd=${3:?avd} out=${4:?output dir}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
export EMU_X86_BOARD=native
# A path that can't run: the native board must not look for QEMU.
export EMU_QEMU=/nonexistent/qemu-system-x86_64
port=5554
adb() { timeout 60 "$adb_bin" -s "emulator-$port" "$@"; }
fail() {
  echo "::error::$1"
  exit 1
}

"$adb_bin" start-server
"$emu" -avd "$avd" -port "$port" -no-audio -verbose >"$out/emu.log" 2>&1 &
pid=$!
trap 'kill -INT "$pid" 2>/dev/null || true; wait "$pid" || true' EXIT
for _ in $(seq 1 900); do
  kill -0 "$pid" 2>/dev/null || fail "emu exited before the boot completed"
  ! grep -q '^emu: boot completed in' "$out/emu.log" || break
  sleep 0.2
done
grep -q '^emu: boot completed in' "$out/emu.log" || fail "the boot didn't complete in 180 s"
adb root >/dev/null || true
for _ in $(seq 1 50); do
  [ "$(adb shell id -u 2>/dev/null | tr -d '\r')" != 0 ] || break
  sleep 0.2
done
adb shell 'echo 0 >/proc/sys/kernel/kptr_restrict; cat /proc/kallsyms' >"$out/kallsyms.txt"
# Let the boot's own work settle, so that some vCPUs are idle.
sleep 15

# profile <seconds>: prints the raw profile's path.
profile() {
  adb emu profile start 1000 "$1" >"$out/start.txt"
  grep -q '^running ' "$out/start.txt" || fail "profile start said: $(cat "$out/start.txt")"
  sleep "$1"
  sleep 0.5
  adb emu profile stop >"$out/stop.txt"
  sed -n 's/^done \([^ ]*\) .*/\1/p' "$out/stop.txt" | tr -d '\r'
}

adb shell 'dd if=/dev/zero of=/dev/null bs=64k count=100000000 >/dev/null 2>&1 & echo $! >/data/local/tmp/dd.pid; wait' &
sleep 1
raw=$(profile 5)
[ -s "$raw" ] || fail "no profile: $(cat "$out/stop.txt")"
cp "$raw" "$out/busy.samples"
# shellcheck disable=SC2016 # the guest's shell expands it
adb shell 'kill $(cat /data/local/tmp/dd.pid)' || true
cat "$out/stop.txt"
python3 -I "$here/x86-profile-check.py" "$out/busy.samples" "$out/kallsyms.txt" | tee "$out/report.txt"

# The same work alone and profiled, in turn: the guest's own clock says how long each took.
# shellcheck disable=SC2016 # the guest's shell expands it
work='s=$(date +%s%N); dd if=/dev/zero of=/dev/null bs=64k count=100000 2>/dev/null; e=$(date +%s%N); echo $(((e - s) / 1000000))'
for round in 1 2 3 4 5; do
  alone=$(adb shell "$work" | tr -d '\r')
  adb emu profile start 1000 60 >/dev/null
  profiled=$(adb shell "$work" | tr -d '\r')
  adb emu profile stop >/dev/null
  echo "round $round: dd alone $alone ms, profiled at 1 kHz $profiled ms" | tee -a "$out/cost.txt"
done
