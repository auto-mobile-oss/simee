#!/usr/bin/env bash
# A power cut right after an image's golden was made (#3273): scripts/ci/golden-cut.sh <emu> <output dir> <label> <seconds from the golden to the cut>
#
# The golden is a copy of its builder's user data, which emu synced when it stopped. After the cut the two must be the same.
set -euo pipefail
emu=$(realpath "$1") out=$2 label=$3 wait=$4
mkdir -p "$out"
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/golden.XXXXXX") loop=""
export ANDROID_AVD_HOME=$work/disk/avd
attach() {
  loop=$(sudo losetup --find --show --direct-io=on "$work/disk.img")
  echo "0 $(sudo blockdev --getsz "$loop") linear $loop 0" | sudo dmsetup create simee-golden
  sudo mount /dev/mapper/simee-golden "$work/disk"
}
mkdir "$work/disk"
truncate -s 24G "$work/disk.img"
mkfs.ext4 -q "$work/disk.img"
attach
sudo chown "$(id -u):$(id -g)" "$work/disk"
mkdir "$ANDROID_AVD_HOME"
image=${ANDROID_HOME:?}/system-images/android-36/default/x86_64
"$emu" -create-avd one -sysdir "$image" -require-golden -cores 4 -memory 2048 -lcd 720x1280@320 2>&1 | tee "$out/$label-build.log" | tail -8
sleep "$wait"
grep -E "^(Dirty|Writeback):" /proc/meminfo >"$out/$label-dirty.txt"
sudo dmsetup suspend --nolockfs --noflush simee-golden
cp --sparse=always "$work/disk.img" "$work/cut.img"
sudo dmsetup resume simee-golden
(cd "$work/disk" && find avd -name '*.img' -path '*golden*' -exec sha256sum {} + && find avd -name '*.img' -path '*one.avd/simee*' -exec sha256sum {} +) | sort -k2 >"$out/$label-before.txt"
for _ in $(seq 1 100); do
  ! sudo umount "$work/disk" 2>/dev/null || break
  sleep 0.1
done
sudo dmsetup remove --retry simee-golden
sudo losetup -d "$loop"
mv "$work/cut.img" "$work/disk.img"
attach
(cd "$work/disk" && find avd -name '*.img' -path '*golden*' -exec sha256sum {} + && find avd -name '*.img' -path '*one.avd/simee*' -exec sha256sum {} +) | sort -k2 >"$out/$label-after.txt" || true
find "$ANDROID_AVD_HOME" -ls >"$out/$label-files.txt" 2>&1 || true
{
  echo "### $label, cut $wait s after the golden"
  echo '```'
  echo "before the cut:"
  cut -c1-12,65- "$out/$label-before.txt"
  echo "after the cut:"
  cut -c1-12,65- "$out/$label-after.txt"
  echo "a new device from it: $("$emu" -create-avd two -sysdir "$image" -cores 4 -memory 2048 -lcd 720x1280@320 2>&1 | grep -iE 'golden|user data' | head -3 | tr '\n' ' ')"
  echo '```'
} | tee "$out/$label.md"
sudo umount -l "$work/disk" || true
sudo dmsetup remove --retry simee-golden || true
sudo losetup -d "$loop" || true
