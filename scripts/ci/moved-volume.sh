#!/usr/bin/env bash
# Boots a device from a volume that another host filled and lost (#5617):
#
#   scripts/ci/moved-volume.sh <simee> <output dir> <volume>
#
# Linux with KVM, root through sudo. <volume> is a mounted file system of its own, listed in /etc/fstab or
# not, with the SDK and an API 36 image in <volume>/sdk. A "host" here is a set of namespaces with its own
# host name, boot ID, PIDs, runtime directory and network, which has nothing but loopback: whatever needs a
# download fails. The first host makes and boots a device and is killed while it runs. On the next ones the
# PID of the emulator that was killed belongs to another program, and a PID lock as the stock emulator
# leaves names it too:
#   - the second has its home on the volume, so the first one's records are all there;
#   - the third has only state, SDK and devices there, with home, cache and locks on its own disk.
# Both must boot the device with what was written to it.
set -euo pipefail
simee=$(realpath "${1:?simee}") out=${2:?output dir} vol=${3:?volume}
mkdir -p "$out"
out=$(realpath "$out")
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/moved.XXXXXX")
avd=$vol/avd/moved.avd
dev=$(findmnt -no SOURCE --mountpoint "$vol")
host_pid=""

# in_host NAME HOME SCRIPT [PID]: runs SCRIPT there as this user, once a program that isn't an emulator has PID.
in_host() {
  local name=$1 home=$2 script=$3 pid=${4:-}
  mkdir -p "$home" "$work/$name"
  cat /proc/sys/kernel/random/uuid >"$work/$name/boot_id"
  # shellcheck disable=SC2016,SC2024 # the shell in the namespaces expands it; the log is this user's
  sudo unshare --uts --pid --mount --net --fork --mount-proc --kill-child bash -euc '
    name=$1 home=$2 script=$3 pid=$4 work=$5 uid=$6 gid=$7 vol=$8 simee=$9
    hostname "$name"
    ip link set lo up
    mount --bind "$work/boot_id" /proc/sys/kernel/random/boot_id
    mkdir -p /run/user && mount -t tmpfs none /run/user
    mount -t tmpfs -o mode=1777 none /tmp
    as_user() { setpriv --reuid "$uid" --regid "$gid" --init-groups "$@"; }
    if [ -n "$pid" ]; then
      echo $((pid - 1)) >/proc/sys/kernel/ns_last_pid
      # A plain fork, then exec: the PID is the program itself.
      setpriv --reuid "$uid" --regid "$gid" --init-groups sleep 100000 &
      [ $! = "$pid" ] || { echo "PID $pid was not free: got $!"; exit 1; }
    fi
    as_user env -i PATH=/usr/bin:/bin CI=1 HOME="$home" USER="$(id -un "$uid")" \
      SIMEE_STATE_DIR="$vol/state" ANDROID_HOME="$vol/sdk" ANDROID_SDK_ROOT="$vol/sdk" ANDROID_AVD_HOME="$vol/avd" \
      SIMEE_CACHE_DIR="$work/cache" SIMEE_RUN_DIR="$work/run" simee="$simee" adb="$vol/sdk/platform-tools/adb" \
      bash -euxc "$script"
  ' host "$name" "$home" "$script" "$pid" "$work/$name" "$(id -u)" "$(id -g)" "$vol" "$simee" >"$out/$name.log" 2>&1
}
dump() {
  tail -60 "$out/$1.log"
  cp "$avd/simee/emu.log" "$out/$1.emu.log" || true
}
# Everything in the running host ends at once; its volume is taken away and attached again.
lose() {
  sudo pkill -KILL -f '^unshare --uts --pid'
  wait "$host_pid" 2>/dev/null || true
  for _ in $(seq 1 100); do
    ! sudo umount "$vol" 2>/dev/null || break
    sleep 0.1
  done
  ! mountpoint -q "$vol" || {
    echo "::error::the volume is still in use after its host went"
    exit 1
  }
  sudo mount "$dev" "$vol"
}
# Boots, says so, and stays up until the host is lost.
# shellcheck disable=SC2016
stay='touch "$HOME/up"; sleep 100000'
# started NAME HOME: waits for `stay`.
started() {
  for _ in $(seq 1 400); do
    [ ! -e "$2/up" ] || return 0
    [ -d "/proc/$host_pid" ] || break
    sleep 1
  done
  echo "::error::$1 did not get its device up"
  dump "$1"
  exit 1
}
# The PID the emulator had, in its host, left where the stock emulator leaves one.
old_pid() {
  local ad
  ad=$(find "$1/Library/Caches/TemporaryItems/avd/running" -name 'pid_*.ini' | sort | tail -1)
  [ -n "$ad" ] || {
    echo "::error::no advertisement was left in $1" >&2
    exit 1
  }
  basename "$ad" .ini | sed 's/^pid_//'
}

mkdir -p "$vol/state" "$vol/avd"
# shellcheck disable=SC2016
in_host host-a "$vol/home" '
  "$simee" create moved --platform android --system-image 36 --ram-mb 2048
  "$simee" boot moved
  serial=$("$adb" devices | sed -n "s/^\(emulator-[0-9]*\).*/\1/p")
  "$adb" -s "$serial" shell "settings put global simee_moved kept; echo kept >/data/local/tmp/moved; sleep 12; sync"
  '"$stay" &
host_pid=$!
started host-a "$vol/home"
rm "$vol/home/up"
pid=$(old_pid "$vol/home")
lose

# shellcheck disable=SC2016
again='
  "$simee" boot moved --timeout 120
  serial=$("$adb" devices | sed -n "s/^\(emulator-[0-9]*\).*/\1/p")
  [ "$("$adb" -s "$serial" shell settings get global simee_moved)" = kept ]
  [ "$("$adb" -s "$serial" shell cat /data/local/tmp/moved)" = kept ]
'
{
  echo "| Host | Home | PID $pid there | The device |"
  echo "|---|---|---|---|"
  echo "| host-a | on the volume | the emulator | made, booted, lost while it ran |"
} | tee "$out/table.md"

printf '%s\0' "$pid" >"$avd/hardware-qemu.ini.lock"
in_host host-b "$vol/home" "$again $stay" "$pid" &
host_pid=$!
started host-b "$vol/home"
rm "$vol/home/up"
echo "| host-b | on the volume | \`sleep\` | booted with its data, lost while it ran |" | tee -a "$out/table.md"
lose

printf '%s\0' "$pid" >"$avd/hardware-qemu.ini.lock"
# shellcheck disable=SC2016
in_host host-c "$work/home-c" "$again"' "$simee" shutdown moved' "$pid" || {
  echo "::error::host-c could not use the device"
  dump host-c
  exit 1
}
echo "| host-c | its own | \`sleep\` | booted with its data, shut down |" | tee -a "$out/table.md"
