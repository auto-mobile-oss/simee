#!/usr/bin/env bash
# Mounts file systems and runs emu-avd's `every_mounted_file_system` test on them (#5614): the
# probe's answers, and a device's disk cloned, written, moved and read back. Then it fills one of
# them and checks that a guest's write waits for space, and takes one away from a watched device (#5615).
#
# Linux: images on loop devices, with sudo: ext4, XFS with and without reflinks, Btrfs, exFAT,
# tmpfs, overlayfs, and NFS from this machine to itself. macOS: disk images (no sudo): APFS,
# case-sensitive APFS, exFAT.
#
#   scripts/check-volumes.sh [cargo nextest options, as --cargo-profile ci]
#
# Every run below selects the same packages, so they are compiled once: the ones the tests are in, or what the options
# select when they name packages or --workspace (CI, whose tests before this one built that). A selection of its own for each run gave
# simee-core other features each time, and it and all above it were compiled again, four times.
set -euo pipefail
cd "$(dirname "$0")/.."

packages=(-p simee-emu -p simee-emu-avd -p simee-emu-sdk -p simee-emu-vmm -p simee-recording)
for option in "$@"; do
  if [ "$option" = --workspace ] || [ "$option" = -p ]; then packages=(); fi
done
# tests FILTER [OPTIONS]: runs the ignored tests it names.
tests() {
  local filter=$1
  shift
  cargo nextest run ${packages[@]+"${packages[@]}"} --run-ignored only --no-capture "$@" -E "$filter"
}

# A short path: sockets are made below it.
work=$(mktemp -d /tmp/simee-vol.XXXXXX)
work=$(cd "$work" && pwd -P)
mounted=()
exported=
volumes=

# Takes away the volume at $0. macOS says "Resource busy" now and then, also with -force, for a moment.
# shellcheck disable=SC2016 # sh expands it
detach='for _ in 1 2 3 4 5 6; do
  hdiutil detach -force "$0" && exit 0
  mount | grep -qF " on $0 (" || exit 0
  sleep 2
done
exit 1'

# Only what this run mounted and made. A mount that won't go keeps its directory.
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  local i left=0
  for ((i = ${#mounted[@]} - 1; i >= 0; i--)); do
    if [ "$(uname)" = Darwin ]; then
      sh -c "$detach" "${mounted[$i]}" || left=1
    else
      sudo umount "${mounted[$i]}" || left=1
      if [ "${mounted[$i]}" = "$work/nfs" ]; then sudo exportfs -u "$exported" || true; fi
    fi
  done
  if [ "$left" = 1 ]; then
    echo "check-volumes: $work has something mounted that wouldn't unmount" >&2
  elif [ "$(uname)" = Darwin ]; then
    rm -rf "$work"
  else
    sudo rm -rf --one-file-system "$work"
  fi
}
trap cleanup EXIT

# add NAME: $work/NAME is ready to test.
add() { volumes+="$1=$work/$1"$'\n'; }

# image NAME SIZE_MB MOUNT_OPTIONS MKFS...: an image with a file system of its own, on a loop device.
image() {
  local name=$1 size=$2 options=$3
  shift 3
  truncate -s "${size}M" "$work/$name.img"
  "$@" "$work/$name.img" >/dev/null
  mkdir "$work/$name"
  # Jobs on one host share its loop devices, and another can take the free one first.
  local try=1
  until sudo mount -o "loop$options" "$work/$name.img" "$work/$name"; do
    [ $((try++)) -lt 5 ] || return 1
    sleep 1
  done
  mounted+=("$work/$name")
  # exFAT has no owners: its mount options give it to this user.
  [ "$name" = exfat ] || sudo chown "$(id -u):$(id -g)" "$work/$name"
  add "$name"
}

if [ "$(uname)" = Darwin ]; then
  for spec in "apfs=APFS" "apfs-case=Case-sensitive APFS" "exfat=ExFAT"; do
    name=${spec%%=*}
    mkdir "$work/$name"
    hdiutil create -quiet -size 200m -fs "${spec#*=}" -volname "simee-$name" "$work/$name.dmg"
    # exFAT has no owners: with them on, its files may be nobody's, and closed to this user.
    owners=on
    [ "$name" != exfat ] || owners=off
    hdiutil attach -quiet -nobrowse -owners "$owners" -mountpoint "$work/$name" "$work/$name.dmg"
    mounted+=("$work/$name")
    add "$name"
  done
else
  image ext4 200 "" mkfs.ext4 -q
  image xfs 320 "" mkfs.xfs -q -m reflink=1
  image xfs-plain 320 "" mkfs.xfs -q -m reflink=0
  image btrfs 256 "" mkfs.btrfs -q
  image exfat 200 ",uid=$(id -u),gid=$(id -g)" mkfs.exfat

  mkdir "$work/tmpfs"
  sudo mount -t tmpfs -o "size=200m,uid=$(id -u),gid=$(id -g)" tmpfs "$work/tmpfs"
  mounted+=("$work/tmpfs")
  add tmpfs

  mkdir "$work/overlay" "$work/ext4/lower" "$work/ext4/upper" "$work/ext4/work"
  sudo mount -t overlay -o "lowerdir=$work/ext4/lower,upperdir=$work/ext4/upper,workdir=$work/ext4/work" overlay "$work/overlay"
  mounted+=("$work/overlay")
  add overlay

  mkdir "$work/ext4/shared" "$work/nfs"
  sudo systemctl start nfs-kernel-server
  exported="127.0.0.1:$work/ext4/shared"
  sudo exportfs -o rw,sync,no_subtree_check,insecure "$exported"
  sudo mount -t nfs -o vers=4.2,soft,timeo=50 "$exported" "$work/nfs"
  mounted+=("$work/nfs")
  add nfs
fi

SIMEE_TEST_VOLUMES=$volumes tests 'package(=simee-emu-avd) & test(=volume::tests::every_mounted_file_system)' "$@"

# One with a size of its own; each is unmounted and removed at the end.
if [ "$(uname)" = Darwin ]; then full=$work/apfs; else full=$work/ext4; fi
SIMEE_TEST_FULL_DISK=$full tests 'package(=simee-emu-vmm) & test(=virtio::blk::tests::a_really_full_disk)' "$@"
# The same disk filled under a clone, a download and a recording.
filling='((package(=simee-emu-avd) | package(=simee-recording)) & test(a_really_full_disk_))'
filling+=' | (package(=simee-emu-sdk) & test(=tests::a_disk_that_fills_during_a_download_says_so_and_the_next_run_resumes))'
SIMEE_TEST_FULL_DISK=$full tests "$filling" --no-fail-fast "$@"

# Last: this one is gone afterwards, by force, as an unplugged drive is.
if [ "$(uname)" = Darwin ]; then
  lost=$work/apfs-case away="sh -c '$detach' $work/apfs-case"
else
  lost=$work/xfs-plain away="sudo umount -l $work/xfs-plain"
fi
SIMEE_TEST_LOSE_DRIVE=$lost SIMEE_TEST_LOSE_WITH=$away \
  tests 'package(=simee-emu) & test(=drive::tests::a_drive_that_goes_away_stops_the_device)' "$@"
for i in "${!mounted[@]}"; do
  if [ "${mounted[$i]}" = "$lost" ]; then unset "mounted[$i]"; fi
done
mounted=(${mounted[@]+"${mounted[@]}"})
