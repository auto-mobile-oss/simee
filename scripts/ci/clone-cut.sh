#!/usr/bin/env bash
# Power cuts right after devices were made from a golden whose clones the drive doesn't have yet (#3273):
#   scripts/ci/clone-cut.sh <emu> <output dir> <kind> <minutes to spend>
# KIND: made (cut 0 to 30 s after it is made, never started), running (started at once, cut 0 to 12 s later), killed (the same, but only
# the emulator is killed: the host runs on), gone (as running, and the golden is deleted before the next start), other (the golden is
# replaced by another build of the same image and shape), many (eight made at once, two of them started, cut 0 to 10 s later).
# The host's boot has to look like another one after a cut: a new boot_id is mounted over the kernel's.
set -euo pipefail
emu=$(realpath "$1") kind=$3 minutes=$4
mkdir -p "$2"
out=$(realpath "$2")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/clone.XXXXXX")
export ANDROID_AVD_HOME=$work/disk/avd
root=$ANDROID_AVD_HOME/.simee-golden table=$out/$kind.md loop="" pids=()
boot=/proc/sys/kernel/random/boot_id
sh() { timeout "${2:-30}" "$adb_bin" -s emulator-5554 shell "$1" </dev/null 2>/dev/null | tr -d '\r' || true; }
attach() {
  loop=$(sudo losetup --find --show --direct-io=on "$work/disk.img")
  echo "0 $(sudo blockdev --getsz "$loop") linear $loop 0" | sudo dmsetup create simee-clone
  sudo mount /dev/mapper/simee-clone "$work/disk"
}
detach() {
  for _ in $(seq 1 100); do
    ! sudo umount "$work/disk" 2>/dev/null || break
    sleep 0.1
  done
  sudo dmsetup remove --retry simee-clone
  sudo losetup -d "$loop"
  loop=""
}
# A process that is writing to the drive goes away only when that is done: sets gone_ms, how long it took.
kill_them() {
  local p t0
  t0=$(date +%s%3N)
  for p in "${pids[@]}"; do kill -KILL -- "-$p" 2>/dev/null || true; done
  for p in "${pids[@]}"; do wait "$p" 2>/dev/null || true; done
  gone_ms=$(($(date +%s%3N) - t0))
  pids=()
  sleep 0.2
}
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  kill_them
  sudo umount "$boot" 2>/dev/null || true
  [ -z "$loop" ] || {
    sudo umount -l "$work/disk" || true
    sudo dmsetup remove --retry simee-clone || true
    sudo losetup -d "$loop" || true
  }
}
trap cleanup EXIT
start() { # AVD PORT LOG
  setsid "$emu" -avd "$1" -port "$2" -no-window -no-audio -no-boot-anim -accel on -verbose >"$3" 2>&1 </dev/null &
  pids+=($!)
}
booted() { # LOG LIMIT
  local t0=$SECONDS
  while [ $((SECONDS - t0)) -lt "$2" ]; do
    ! grep -q '^emu: boot completed' "$1" || {
      took="$(sed -nE 's/^emu: boot completed in ([0-9.]+)s.*/\1/p' "$1" | head -1) s"
      return 0
    }
    kill -0 "${pids[-1]}" 2>/dev/null || {
      took="emulator exited"
      return 1
    }
    sleep 0.05
  done
  took="no boot in $2 s"
  return 1
}
cut_power() {
  sudo dmsetup suspend --nolockfs --noflush simee-clone
  cp --sparse=always "$work/disk.img" "$work/cut.img"
  sudo dmsetup resume simee-clone
  kill_them
  detach
  mv "$work/cut.img" "$work/disk.img"
  attach
  ! mountpoint -q "$boot" || sudo umount "$boot"
  cat /proc/sys/kernel/random/uuid >"$work/boot_id"
  sudo mount --bind "$work/boot_id" "$boot"
  [ "$(cat "$boot")" = "$(cat "$work/boot_id")" ]
}
make() { "$emu" -create-avd "$1" -sysdir "$ANDROID_HOME/system-images/android-36/default/x86_64" -cores 4 -memory 2048 -lcd 720x1280@320 -require-golden; }
# What a start finds.
there() {
  local s=$ANDROID_AVD_HOME/$1.avd/simee
  if [ -e "$s/userdata.img" ]; then
    echo "a device"
  elif [ -e "$s/golden-clone" ]; then
    echo "an unfinished clone"
  elif [ -e "$ANDROID_AVD_HOME/$1.ini" ]; then
    echo "a config alone"
  else
    echo "nothing"
  fi
}
# check NAME ROUND: starts it and says whether it is whole; sets result, next, packages.
check() {
  local log=$out/$kind-$2-$1-after.log
  result=ok packages="" next=""
  start "$1" 5554 "$log"
  if booted "$log" 180; then
    next=$took
    ! grep -q 'made it again from the golden' "$log" || next="$next, made again"
    ! grep -q 'it starts with a first boot' "$log" || next="$next, first boot"
    timeout 30 "$adb_bin" -s emulator-5554 wait-for-device || true
    "$adb_bin" -s emulator-5554 root >/dev/null 2>&1 || true
    sleep 3
    timeout 30 "$adb_bin" -s emulator-5554 wait-for-device || true
    packages=$(sh 'pm list packages | wc -l')
    [ "$(sh 'echo x >/data/local/tmp/x && fsync /data/local/tmp/x && cat /data/local/tmp/x')" = x ] || result="/data can't be written"
    [ "${packages:-0}" -gt 50 ] || result="packages are missing"
    errors=$(sh 'dmesg | grep -ciE "EXT4-fs (error|warning)|F2FS-fs.*(error|corrupt|inconsisten|invalid)|fs_mgr.*(fail|unable)"')
    [ "${errors:-0}" = 0 ] || result="$result; $errors file system errors"
    [ -e "$ANDROID_AVD_HOME/$1.avd/simee/userdata.img" ] || result="$result; no user data under its name after the boot"
    [ ! -e "$ANDROID_AVD_HOME/$1.avd/simee/golden-clone" ] || result="$result; the mark is still there"
  else
    next=$took result="didn't boot"
    cp "$ANDROID_AVD_HOME/$1.avd/simee/console.log" "$out/$kind-$2-$1-console.log" 2>/dev/null || true
  fi
  kill_them
}
mkdir "$work/disk"
truncate -s 40G "$work/disk.img"
mkfs.ext4 -q "$work/disk.img"
attach
sudo chown "$(id -u):$(id -g)" "$work/disk"
mkdir "$ANDROID_AVD_HOME"
if [ "$kind" = other ]; then
  make other
  "$emu" -delete-avd other
  cp -a --sparse=always "$root" "$work/other"
  rm -rf "${root:?}"
fi
make first
"$emu" -delete-avd first
sync
detach
cp --sparse=always "$work/disk.img" "$work/new.img"
attach
{
  echo "| Round | Device | Cut | On the disk after it | Next start | Packages | Result |"
  echo "|---|---|---|---|---|---|---|"
} | tee "$table"
rounds=0 bad=0 checked=0 again=0 fresh=0
until=$((SECONDS + minutes * 60))
while [ "$SECONDS" -lt "$until" ]; do
  r=$((rounds + 1)) names=(cut)
  if [ "$kind" = many ]; then
    names=(m1 m2 m3 m4 m5 m6 m7 m8) making=()
    for n in "${names[@]}"; do
      make "$n" >"$out/$kind-$r-$n-create.log" 2>&1 &
      making+=($!)
    done
    for p in "${making[@]}"; do wait "$p"; done
    start m1 5554 "$out/$kind-$r-m1-first.log"
    start m2 5556 "$out/$kind-$r-m2-first.log"
    limit=10
  else
    make cut >"$out/$kind-$r-create.log" 2>&1
    limit=30
    [ "$kind" = made ] || {
      start cut 5554 "$out/$kind-$r-first.log"
      limit=12
      # Close to the time in which the copy goes to the drive.
      [ "$kind" != killed ] || limit=4
    }
  fi
  at=$(awk -v r=$RANDOM -v l=$limit 'BEGIN { printf "%.1f", r / 32768 * l }')
  sleep "$at"
  if [ "$kind" = killed ]; then
    kill_them
    at="$at s, gone after $(awk -v m=$gone_ms 'BEGIN { printf "%.2f", m / 1000 }')"
  else
    cut_power
  fi
  case $kind in
    gone) rm -rf "${root:?}" ;;
    other)
      rm -rf "${root:?}"
      cp -a --sparse=always "$work/other" "$root"
      ;;
  esac
  for n in "${names[@]}"; do
    found=$(there "$n")
    ls -las "$ANDROID_AVD_HOME/$n.avd/simee" >"$out/$kind-$r-$n-ls.txt" 2>&1 || true
    check "$n" "$r"
    checked=$((checked + 1))
    [ "$result" = ok ] || bad=$((bad + 1))
    case $next in *again*) again=$((again + 1)) ;; *"first boot"*) fresh=$((fresh + 1)) ;; esac
    echo "| $r | $n | $at s | $found | $next | $packages | $result |" | tee -a "$table"
  done
  detach
  cp --sparse=always --remove-destination "$work/new.img" "$work/disk.img"
  attach
  rounds=$r
done
{
  echo
  echo "$kind: $rounds rounds, $checked devices started afterwards: $again were made again from the golden, $fresh had a first boot, $bad went wrong."
} | tee -a "$table"
