#!/usr/bin/env bash
# Boots an x86_64 Android device the way docs/install.md "Linux: Android with KVM" tells a user to, on a
# host with no QEMU, with nothing naming a board (#4826) or a CPU:
#
#   scripts/ci/x86-user-boot.sh <simee> <output dir> [kvm|soft]
#
# `soft` is a host without a usable /dev/kvm, where simee's own x86-64 CPU runs the guest (#4841).
# `emu` is the one beside <simee>. `simee tooling setup` installs platform-tools, the API 36 google_apis
# image and the renderer into $ANDROID_HOME, `simee create` makes a device, `simee boot` starts it, adb
# reads `sys.boot_completed`, and `simee shutdown` stops it. Fails unless emu's own process holds the
# guest's KVM vCPUs (simee's own x86 board; QEMU's are in QEMU's process) or, with `soft`, holds no KVM file
# and emu's log names simee's own CPU, and if a QEMU was on the host, was fetched, or ran at any time.
# Every wait is bounded.
#
# It accepts no license: SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 in the environment does (docs/cli.md).
set -euo pipefail
simee=$(realpath "${1:?simee}") out=${2:?output dir} cpu=${3:-kvm}
# A first boot on simee's own CPU takes minutes; `simee boot` itself gives up after 900 s there.
case $cpu in kvm) boot_s=400 ;; soft) boot_s=930 ;; *) echo "usage: $0 <simee> <output dir> [kvm|soft]" >&2 && exit 2 ;; esac
emu=$(dirname "$simee")/emu
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
name=user
mkdir -p "$out"
unset EMU_X86_BOARD EMU_X86_CPU EMU_QEMU
watcher="" pid=
fail() {
  echo "::error::$1"
  [ ! -s "$out/emu.log" ] || tail -50 "$out/emu.log"
  exit 1
}
# Only the device this script booted, and only by the PID read from its command line.
cleanup() {
  [ -z "$watcher" ] || kill "$watcher" 2>/dev/null || true
  [ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true
}
trap cleanup EXIT

# run <log> <seconds> <command>...: to a file, not a pipe that a process left behind would hold open.
run() {
  local log=$out/$1 limit=$2 rc=0
  shift 2
  echo "\$ $*"
  timeout "$limit" "$@" >"$log" 2>&1 </dev/null || rc=$?
  cat "$log"
  [ "$rc" = 0 ] || fail "'$*' exited $rc (124: not done in $limit s)"
}
# field <json file> <key>
field() { python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1])).get(sys.argv[2]) or "")' "$1" "$2"; }
# no_qemu <when>: no QEMU system emulator on the PATH or in the SDK.
no_qemu() {
  local found
  found=$(compgen -c qemu-system || true)$(find "$ANDROID_HOME" -name 'qemu-system*' 2>/dev/null || true)
  [ -z "$found" ] || fail "$1 there is a QEMU: $found"
}

if [ "$cpu" = soft ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then fail "/dev/kvm is usable: this host isn't one without KVM"; fi
no_qemu "before setup"
# Process names, ten times a second from here to the end: a QEMU that starts and dies counts too.
while :; do
  pgrep -l qemu-system || true
  sleep 0.1
done >"$out/qemu-processes.txt" 2>&1 &
watcher=$!

echo "::group::Set up"
run accel.txt 30 "$emu" -accel-check
# As a person's yes to the plan it prints: the plan's token.
timeout 60 "$simee" tooling setup --platform android --plan --json >"$out/plan.json" </dev/null || fail "no setup plan (exit $?)"
cat "$out/plan.json"
token=$(field "$out/plan.json" plan_token)
[ -n "$token" ] || fail "the setup plan has no token"
rc=0
timeout 1200 "$simee" tooling setup --platform android --plan-token "$token" --json >"$out/setup.json" </dev/null || rc=$?
cat "$out/setup.json"
[ "$rc" = 0 ] || fail "setup exited $rc (124: not done in 1200 s)"
# It exits 0 for a run that stopped, too.
[ "$(field "$out/setup.json" status)" = complete ] || fail "setup didn't complete"
# The other documented way to the same packages, and the one that can fetch a QEMU.
run provision.txt 600 "$emu" -provision 36 -tag google_apis -abi x86_64
no_qemu "after setup"
echo "::endgroup::"

echo "::group::Create and boot"
run create.txt 60 "$simee" create "$name" --platform android --system-image 36
start=$(date +%s%3N)
rc=0
timeout "$boot_s" "$simee" boot "$name" >"$out/boot.txt" 2>&1 </dev/null || rc=$?
ms=$(($(date +%s%3N) - start))
cat "$out/boot.txt"
pid=$(pgrep -o -f -- "/emu -avd $name " || true)
cp "${ANDROID_AVD_HOME:?}/$name.avd/simee/emu.log" "$out/emu.log" 2>/dev/null || true
[ "$rc" = 0 ] || fail "simee boot exited $rc (124: not done in $boot_s s)"
[ -n "$pid" ] || fail "simee boot succeeded, and no emu runs $name"
serial=$(sed -n "s/^emu: $name on \(emulator-[0-9]*\) .*/\1/p" "$out/emu.log")
[ -n "$serial" ] || fail "emu.log names no serial"
booted=
for _ in $(seq 1 60); do
  booted=$(timeout 10 "$adb_bin" -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r') || true
  [ "$booted" != 1 ] || break
  sleep 1
done
[ "$booted" = 1 ] || fail "adb never read sys.boot_completed=1 from $serial"
echo "booted on $serial, $ms ms after simee boot was started"
echo "$ms" >"$out/boot-ms.txt"
echo "::endgroup::"

echo "::group::What runs the guest"
readlink "/proc/$pid/exe"
# The kernel names a VM's files: anon_inode:kvm-vm, anon_inode:kvm-vcpu:0.
find "/proc/$pid/fd" -type l -printf '%l\n' 2>/dev/null | grep '^anon_inode:kvm-' | sort | tee "$out/kvm-files.txt" || true
if [ "$cpu" = soft ]; then
  [ ! -s "$out/kvm-files.txt" ] || fail "emu's process has a KVM VM: the guest isn't on simee's own CPU"
  grep "guest CPU is simee's own x86-64 CPU" "$out/emu.log" || fail "emu's log doesn't say that simee's own CPU runs the guest"
else
  grep -q '^anon_inode:kvm-vm' "$out/kvm-files.txt" || fail "emu's process has no KVM VM: the guest isn't on simee's own board"
  grep -q '^anon_inode:kvm-vcpu' "$out/kvm-files.txt" || fail "emu's process has no KVM vCPU: the guest isn't on simee's own board"
fi
echo "::endgroup::"

echo "::group::Shut down"
run shutdown.txt 60 "$simee" shutdown "$name"
for _ in $(seq 1 100); do
  kill -0 "$pid" 2>/dev/null || break
  sleep 0.2
done
if kill -0 "$pid" 2>/dev/null; then fail "emu still runs 20 s after simee shutdown"; fi
pid=
cp "$ANDROID_AVD_HOME/$name.avd/simee/emu.log" "$out/emu.log"
no_qemu "after the boot"
kill -0 "$watcher" 2>/dev/null || fail "the watch for QEMU processes ended early"
kill "$watcher"
wait "$watcher" 2>/dev/null || true
watcher=
[ ! -s "$out/qemu-processes.txt" ] || fail "a QEMU ran: $(sort -u "$out/qemu-processes.txt" | tr '\n' ' ')"
echo "::endgroup::"
echo "API 36 booted with simee boot in $ms ms on simee's own x86 board ($cpu), no QEMU"
