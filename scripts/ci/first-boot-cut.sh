#!/usr/bin/env bash
# A power cut during a device's first boot, and in the same session after it (#3273):
#
#   scripts/ci/first-boot-cut.sh <emu> <output dir> <label> <disk cache mode> <minutes to spend>
#
# Each round is a new device (-no-golden). Three kinds of round take turns: a cut at a random moment of the first boot, one
# in the 4 s around boot completed, and one after 20 to 80 s of synced writes in that same session. Then the device starts from
# what had reached the disk. It must boot; a device that is there must be whole, and hold what was synced.
#
# KIND=clone: instead, each round makes a device from the image's golden and cuts the power 0 to 30 s later, before its first start.
# KIND=fresh: each round makes a device without a golden, starts it at once and cuts the power 0 to 12 s later.
set -euo pipefail
kind=${KIND:-first}
emu=$(realpath "$1") out=$2 label=$3 mode=$4 minutes=$5
mkdir -p "$out"
out=$(realpath "$out")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb serial=emulator-5554
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/first.XXXXXX")
export ANDROID_AVD_HOME=$work/disk/avd
state=$ANDROID_AVD_HOME/cut.avd/simee table=$out/$label.md loop="" pid=""
# Never fails: `grep -c` in the guest exits with 1 when it counts nothing.
sh() { timeout "${2:-30}" "$adb_bin" -s "$serial" shell "$1" </dev/null 2>/dev/null | tr -d '\r' || true; }
attach() {
  loop=$(sudo losetup --find --show --direct-io=on "$work/disk.img")
  echo "0 $(sudo blockdev --getsz "$loop") linear $loop 0" | sudo dmsetup create simee-first
  sudo mount /dev/mapper/simee-first "$work/disk"
}
detach() {
  for _ in $(seq 1 100); do
    ! sudo umount "$work/disk" 2>/dev/null || break
    sleep 0.1
  done
  sudo dmsetup remove --retry simee-first
  sudo losetup -d "$loop"
  loop=""
}
kill_it() {
  [ -z "$pid" ] || kill -KILL -- "-$pid" 2>/dev/null || true
  pid=""
  sleep 1
}
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  kill_it
  [ -z "$loop" ] || {
    sudo umount -l "$work/disk" || true
    sudo dmsetup remove --retry simee-first || true
    sudo losetup -d "$loop" || true
  }
}
trap cleanup EXIT
start() {
  SIMEE_DISK_CACHE=$mode setsid "$emu" -avd cut -port 5554 -no-window -no-audio -no-boot-anim -accel on -verbose >"$1" 2>&1 </dev/null &
  pid=$!
}
# booted LOG LIMIT: waits for emu's own `boot completed` line; sets `took`.
booted() {
  local t0=$SECONDS
  while [ $((SECONDS - t0)) -lt "$2" ]; do
    ! grep -q '^emu: boot completed' "$1" || {
      took="$(sed -nE 's/^emu: boot completed in ([0-9.]+)s.*/\1/p' "$1" | head -1) s"
      return 0
    }
    kill -0 "$pid" 2>/dev/null || {
      took="emulator exited"
      return 1
    }
    sleep 0.05
  done
  took="no boot in $2 s"
  return 1
}
cut_power() {
  # What was reported by now: the disk goes on for a moment after the copy, and so does the guest.
  [ -z "$sums" ] || cp "$sums.raw" "$sums.cut"
  sudo dmsetup suspend --nolockfs --noflush simee-first
  cp --sparse=always "$work/disk.img" "$work/cut.img"
  sudo dmsetup resume simee-first
  kill_it
  detach
  mv "$work/cut.img" "$work/disk.img"
  attach
}
mkdir "$work/disk"
truncate -s 24G "$work/disk.img"
mkfs.ext4 -q "$work/disk.img"
attach
sudo chown "$(id -u):$(id -g)" "$work/disk"
mkdir "$ANDROID_AVD_HOME"
create=(-sysdir "$ANDROID_HOME/system-images/android-36/default/x86_64" -cores 4 -memory 2048 -lcd 720x1280@320)
if [ "$kind" = clone ]; then
  "$emu" -create-avd first "${create[@]}" -require-golden
  "$emu" -delete-avd first
  sync
elif [ "$kind" = first ]; then
  "$emu" -create-avd cut "${create[@]}" -no-golden
fi
detach
cp --sparse=always "$work/disk.img" "$work/new.img"
attach
# shellcheck disable=SC2016 # the guest's shell expands it
write='mkdir -p /data/local/tmp/w; cd /data/local/tmp/w; i=0
while true; do i=$((i+1)); dd if=/dev/urandom of=f$i bs=16384 count=$((i % 64 + 1)) 2>/dev/null; fsync f$i; fsync .; echo "$(sha256sum f$i)"; sleep 0.1; done'
{
  echo "| Round | Cut | On the disk after it | Next start | Packages | Crashes | Synced files kept | Result |"
  echo "|---|---|---|---|---|---|---|---|"
} | tee "$table"
rounds=0 bad=0 none=0 again=0 kept=0 lost=0 total=0
until=$((SECONDS + minutes * 60))
while [ "$SECONDS" -lt "$until" ]; do
  r=$((rounds + 1)) sums="" t=0
  if [ "$kind" = clone ]; then
    "$emu" -create-avd cut "${create[@]}" >"$out/$label-$r-create.log" 2>&1
    round=clone
  elif [ "$kind" = fresh ]; then
    "$emu" -create-avd cut "${create[@]}" -no-golden >"$out/$label-$r-create.log" 2>&1
    start "$out/$label-$r-first.log"
    round=1
  else
    start "$out/$label-$r-first.log"
    round=$((r % 3))
  fi
  case $round in
    clone)
      at=$((RANDOM % 31))
      sleep "$at"
      when="$at s after it was made ($(grep -oE 'in [0-9.]+ s, [a-z ]+' "$out/$label-$r-create.log" | tail -1 || true))"
      ;;
    1)
      at=$(awk -v r=$RANDOM 'BEGIN { printf "%.1f", 0.3 + r / 32768 * 12 }')
      sleep "$at"
      when="$at s after the start"
      ;;
    2)
      booted "$out/$label-$r-first.log" 240 || true
      at=$(awk -v r=$RANDOM 'BEGIN { printf "%.1f", r / 32768 * 4 }')
      sleep "$at"
      when="$at s after boot completed ($took)"
      ;;
    *)
      booted "$out/$label-$r-first.log" 240 || true
      sleep 3
      at=$((RANDOM % 61 + 20))
      sums=$out/$label-$r-sums
      timeout 300 "$adb_bin" -s "$serial" root >/dev/null 2>&1 || true
      sleep 3
      timeout 300 "$adb_bin" -s "$serial" shell "$write" >"$sums.raw" 2>/dev/null </dev/null &
      sleep "$at"
      when="after $at s of synced writes"
      ;;
  esac
  cut_power
  # Which names are there: the real one, the first boot's, neither.
  if [ -e "$state/userdata.img" ]; then
    there="a device" kept=$((kept + 1))
  elif [ -e "$state/.userdata.img.first-boot" ]; then
    there="an unfinished first boot" again=$((again + 1))
  else
    there="no device" none=$((none + 1))
  fi
  # The directory's listing, sizes and blocks, for a round that goes wrong.
  ls -las "$state" >"$out/$label-$r-ls.txt" 2>&1 || true
  start "$out/$label-$r-after.log"
  result=ok packages="" crashes="" files=""
  if booted "$out/$label-$r-after.log" 180; then
    next="$took"
    ! grep -q 'was interrupted: starting it over' "$out/$label-$r-after.log" || next="$next, started over"
    timeout 30 "$adb_bin" -s "$serial" wait-for-device || true
    "$adb_bin" -s "$serial" root >/dev/null 2>&1 || true
    sleep 5
    timeout 30 "$adb_bin" -s "$serial" wait-for-device || true
    packages=$(sh 'pm list packages | wc -l')
    crashes=$(sh 'logcat -b crash -d | grep -cE "FATAL EXCEPTION|Fatal signal"')
    [ "$(sh 'echo x >/data/local/tmp/x && fsync /data/local/tmp/x && cat /data/local/tmp/x')" = x ] || result="/data can't be written"
    [ "${packages:-0}" -gt 50 ] || result="packages are missing"
    errors=$(sh 'dmesg | grep -ciE "EXT4-fs (error|warning)|F2FS-fs.*(error|corrupt|inconsisten|invalid)|fs_mgr.*(fail|unable)"')
    [ "${errors:-0}" = 0 ] || result="$result; $errors file system errors"
    if [ -n "$sums" ]; then
      tr -d '\r' <"$sums.cut" | grep -E '^[0-9a-f]{64}  f[0-9]+$' >"$sums" || true
      sh 'cd /data/local/tmp/w && sha256sum f*' 180 >"$sums.found" || true
      t=$(wc -l <"$sums")
      k=$(sort "$sums" | comm -12 - <(sort "$sums.found") | wc -l)
      files="$k of $t" lost=$((lost + t - k)) total=$((total + t))
    fi
  else
    next=$took result="didn't boot"
    cp "$state/console.log" "$out/$label-$r-console.log" 2>/dev/null || true
  fi
  [ "$result" = ok ] || bad=$((bad + 1))
  echo "| $r | $when | $there | $next | $packages | $crashes | $files | $result |" | tee -a "$table"
  kill_it
  detach
  cp --sparse=always --remove-destination "$work/new.img" "$work/disk.img"
  attach
  rounds=$r
done
{
  echo
  echo "$label ($mode): $rounds cuts; the next start found a device $kept times, an unfinished first boot $again times, none $none times. $bad rounds went wrong. $lost of $total synced files lost."
} | tee -a "$table"
