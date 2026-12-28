#!/usr/bin/env bash
# Boots and stops x86_64 Android devices whose images are on a slow disk (#5616), and prints a table:
#
#   scripts/ci/slow-disk.sh <simee> <output dir> <delay ms> <MB/s> <IOPS, 0: no limit> [devices] [rounds]
#
# Linux with KVM, root through sudo. The disk is an ext4 image behind device-mapper's `delay` target,
# which holds each request, and this script's processes are in a cgroup whose `io.max` limits them to
# the disk's rate together, as one drive serves its queue. Everything is installed at full speed first.
#
# 1. A first boot, then a second one, each from an empty page cache.
# 2. A stop with `simee shutdown` and one with SIGINT, each right after the guest wrote 400 MB.
# 3. What a guest's fsync costs, and a boot, with `-disk-cache fsync` against the default.
# 4. All devices at once against one after another, from an empty page cache, <rounds> times.
#
# SLOW_BOOT_TIMEOUT: seconds `simee boot` may take, in place of its default, to see how long a boot
# takes that the default ends.
#
# It fails when a command gives up although the device was getting on: that is what it looks for. A device that
# came up with a "not responding" dialog is named in the table, no failure.
# Times are for comparing runs in one job, never for docs/benchmarks.md.
set -euo pipefail
simee=$(realpath "${1:?simee}") out=${2:?output dir} delay=${3:?delay ms} mbps=${4:?MB/s} iops=${5:?IOPS}
devices=${6:-3} rounds=${7:-2}
mkdir -p "$out"
out=$(realpath "$out")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/slow.XXXXXX")
export SIMEE_STATE_DIR=$work/state
table=$out/table.md failed=0
loop="" mounted=""

now() { date +%s%3N; }
secs() { python3 -I -c 'import sys; print(f"{int(sys.argv[1]) / 1000:.1f}")' "$1"; }
note() { echo "| $1 | $2 | $3 |" | tee -a "$table"; }
pid_of() { pgrep -o -f -- "/emu -avd $1 " || true; }

# Only the devices this script booted, by PID.
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  local i p
  for ((i = 1; i <= devices; i++)); do
    p=$(pid_of "slow$i")
    [ -z "$p" ] || kill -KILL "$p" 2>/dev/null || true
  done
  echo $$ | sudo tee /sys/fs/cgroup/cgroup.procs >/dev/null || true
  sleep 1
  [ -z "$mounted" ] || sudo umount -l "$work/disk" || true
  sudo dmsetup remove --retry simee-slow 2>/dev/null || true
  [ -z "$loop" ] || sudo losetup -d "$loop" || true
}
trap cleanup EXIT

echo "::group::The disk"
sudo modprobe dm-delay || {
  sudo apt-get install -yq --no-install-recommends "linux-modules-extra-$(uname -r)"
  sudo modprobe dm-delay
}
truncate -s 40G "$work/disk.img"
loop=$(sudo losetup --find --show --direct-io=on "$work/disk.img")
sectors=$(sudo blockdev --getsz "$loop")
echo "0 $sectors delay $loop 0 0" | sudo dmsetup create simee-slow
sudo mkfs.ext4 -q /dev/mapper/simee-slow
mkdir "$work/disk"
sudo mount /dev/mapper/simee-slow "$work/disk"
mounted=1
sudo chown "$(id -u):$(id -g)" "$work/disk"
cp -a "$ANDROID_HOME" "$work/disk/sdk"
export ANDROID_HOME=$work/disk/sdk ANDROID_SDK_ROOT=$work/disk/sdk ANDROID_AVD_HOME=$work/disk/avd
mkdir "$ANDROID_AVD_HOME"
for ((i = 1; i <= devices; i++)); do "$simee" create "slow$i" --platform android --system-image 36 --ram-mb 2048; done
sync
sudo dmsetup suspend simee-slow
echo "0 $sectors delay $loop 0 $delay" | sudo dmsetup load simee-slow
sudo dmsetup resume simee-slow
dev=$(lsblk -dno MAJ:MIN /dev/mapper/simee-slow | tr -d ' ')
echo +io | sudo tee /sys/fs/cgroup/cgroup.subtree_control >/dev/null
sudo mkdir -p /sys/fs/cgroup/simee-slow
limit="$dev rbps=$((mbps * 1000000)) wbps=$((mbps * 1000000))"
[ "$iops" = 0 ] || limit+=" riops=$iops wiops=$iops"
echo "$limit" | sudo tee /sys/fs/cgroup/simee-slow/io.max
echo $$ | sudo tee /sys/fs/cgroup/simee-slow/cgroup.procs >/dev/null
cold() {
  sync
  echo 3 | sudo tee /proc/sys/vm/drop_caches >/dev/null
}
cold
dd if="$(find "$ANDROID_HOME/system-images" -name system.img | head -1)" of=/dev/null bs=1M count=200 2>&1 | tail -1
echo "::endgroup::"

{
  echo "| Step | Time | Result |"
  echo "|---|---|---|"
} >"$table"

# boot NAME LOG: with simee's own time limit; when that ends it, waits on to see whether the device
# would have come up. Sets `ms` and `said`.
boot() {
  local name=$1 log=$out/$2.log start p serial rc=0
  start=$(now)
  timeout 1700 "$simee" boot "$name" ${SLOW_BOOT_TIMEOUT:+--timeout "$SLOW_BOOT_TIMEOUT"} >"$log" 2>&1 </dev/null || rc=$?
  ms=$(($(now) - start)) said=booted
  [ "$rc" != 0 ] || return 0
  # Android's own dialog, with the device up: the disk's doing, not a time limit's.
  if grep -q "dialog was still up after waiting" "$log"; then
    said="booted, with a \"not responding\" dialog"
    return 0
  fi
  said="gave up: $(tail -1 "$log" | cut -c1-200 | tr '|' '/')"
  p=$(pid_of "$name")
  if [ -z "$p" ]; then
    said+="; emu is gone"
    return 0
  fi
  serial=$(sed -n "s/^emu: $name on \(emulator-[0-9]*\) .*/\1/p" "$ANDROID_AVD_HOME/$name.avd/simee/emu.log" | tail -1)
  while [ $(($(now) - start)) -lt 1500000 ] && kill -0 "$p" 2>/dev/null; do
    if [ "$(timeout 10 "$adb_bin" -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then
      said+="; it was up after $(secs $(($(now) - start))) s"
      return 0
    fi
    sleep 1
  done
  said+="; never came up"
}
judge() { [[ $said = booted* ]] || failed=1; }

echo "::group::One device"
for step in "First boot" "Second boot"; do
  cold
  boot slow1 "$(echo "$step" | tr ' ' -)"
  judge
  note "$step" "$(secs "$ms") s" "$said"
  serial=$(sed -n "s/^emu: slow1 on \(emulator-[0-9]*\) .*/\1/p" "$ANDROID_AVD_HOME/slow1.avd/simee/emu.log" | tail -1)
  timeout 900 "$adb_bin" -s "$serial" shell 'head -c 400000000 /dev/urandom > /data/local/tmp/big; sync' || true
  p=$(pid_of slow1)
  grep -E "Dirty|Writeback:" /proc/meminfo
  start=$(now) rc=0 how="simee shutdown"
  if [ "$step" = "First boot" ]; then
    timeout 900 "$simee" shutdown slow1 >"$out/stop.log" 2>&1 || rc=$?
  else
    how=SIGINT
    kill -INT "$p"
  fi
  asked=$(($(now) - start))
  while kill -0 "$p" 2>/dev/null; do sleep 0.1; done
  tail -3 "$ANDROID_AVD_HOME/slow1.avd/simee/emu.log"
  why=$(grep -E "shutdown took over|syncing disk" "$ANDROID_AVD_HOME/slow1.avd/simee/emu.log" | tail -1 | cut -c1-160 || true)
  [ "$rc" = 0 ] || why="gave up after $(secs "$asked") s: $(tail -1 "$out/stop.log" | cut -c1-160)"
  [ -z "$why" ] || failed=1
  note "Stop after 400 MB written, $how" "$(secs $(($(now) - start))) s" "${why:-in order}"
done
echo "::endgroup::"

stop_all() {
  for ((i = 1; i <= devices; i++)); do timeout 900 "$simee" shutdown "slow$i" >/dev/null 2>&1 || true; done
  for ((i = 1; i <= devices; i++)); do while [ -n "$(pid_of "slow$i")" ]; do sleep 0.2; done; done
}
echo "::group::Guest flushes"
real_emu=$(realpath "$(dirname "$simee")/emu")
mkdir "$work/fsync"
printf '#!/bin/sh\nexec "%s" "$@" -disk-cache fsync\n' "$real_emu" >"$work/fsync/emu"
chmod +x "$work/fsync/emu"
for cache in unsafe fsync; do
  use=$real_emu
  [ "$cache" = unsafe ] || use=$work/fsync/emu
  cold
  SIMEE_EMU=$use boot slow1 "cache-$cache"
  judge
  note "Boot, -disk-cache $cache" "$(secs "$ms") s" "$said"
  # The flag reached emu.
  tr '\0' ' ' <"/proc/$(pid_of slow1)/cmdline" | grep -c -- '-disk-cache fsync' || [ "$cache" = unsafe ]
  serial=$(sed -n "s/^emu: slow1 on \(emulator-[0-9]*\) .*/\1/p" "$ANDROID_AVD_HOME/slow1.avd/simee/emu.log" | tail -1)
  # shellcheck disable=SC2016 # the guest's shell expands it
  flush='i=0; while [ $i -lt 100 ]; do dd if=/dev/zero of=/data/local/tmp/f bs=4096 count=1 conv=fsync 2>/dev/null; i=$((i+1)); done'
  start=$(now)
  timeout 900 "$adb_bin" -s "$serial" shell "$flush" || failed=1
  note "100 small files written with fsync, -disk-cache $cache" "$(secs $(($(now) - start))) s" ""
  timeout 900 "$simee" shutdown slow1
  while [ -n "$(pid_of slow1)" ]; do sleep 0.2; done
done
echo "::endgroup::"

echo "::group::Several devices"
for ((i = 2; i <= devices; i++)); do
  boot "slow$i" "prepare-$i"
  judge
done
stop_all
for ((r = 1; r <= rounds; r++)); do
  order="together one-by-one"
  [ $((r % 2)) = 1 ] || order="one-by-one together"
  for way in $order; do
    cold
    start=$(now)
    jobs=()
    for ((i = 1; i <= devices; i++)); do
      (
        boot "slow$i" "$way-$r-$i"
        echo "$(secs $(($(now) - start))) $said" >"$out/$way-$r-$i.txt"
      ) &
      jobs+=($!)
      [ "$way" = together ] || wait "$!"
    done
    wait "${jobs[@]}" || true
    all=$(secs $(($(now) - start)))
    grep -hvEq "^[0-9.]+ booted" "$out/$way-$r"-*.txt && failed=1
    note "$devices devices $way, round $r" "$all s" "each done after: $(cut -d' ' -f1 "$out/$way-$r"-*.txt | tr '\n' ' ')$(grep -hv " booted$" "$out/$way-$r"-*.txt | cut -d' ' -f2- | head -1 || true)"
    stop_all
  done
done
echo "::endgroup::"
cat "$table"
exit "$failed"
