#!/usr/bin/env bash
# What scripts/ec2/session.py runs on an EC2 instance (#5619). It works from ~/tree, with simee and emu in
# ~/bin and results in ~/out:
#
#   on-instance.sh prepare NAME=VOLUME_ID...    packages, KVM, file systems on /mnt/NAME and /mnt/nvme, the SDK
#   on-instance.sh measure NAME DEVICES ROUNDS  boots, and `shutdown --all`, with everything on /mnt/NAME
#   on-instance.sh arm DEVICES                  devices on /mnt/ssd with something written, and the units
#   on-instance.sh watch                        says once a second what still runs, until the machine is gone
#   on-instance.sh takeover DEVICES             on the next instance: do they boot, with what was written?
#
# SIMEE_EC2_ROOT (/mnt), and `prepare`'s NAME=/dev/... in place of a volume's ID, are for trying it elsewhere.
set -euo pipefail
cd "$(dirname "$0")"
root=${SIMEE_EC2_ROOT:-/mnt}
bin=$HOME/bin out=$HOME/out
export PATH=$bin:$PATH
# Accepts the Android SDK License for what the setup downloads, as CI does.
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
mkdir -p "$out"

fail() {
  echo "on-instance.sh: $1" >&2
  exit 1
}
use() {
  mountpoint -q "$root/$1" || fail "$root/$1 isn't mounted"
  export ANDROID_HOME=$root/$1/sdk ANDROID_SDK_ROOT=$root/$1/sdk RUNNER_TEMP=$root/$1/tmp
  mkdir -p "$RUNNER_TEMP"
}
# The devices that move to another instance: everything of theirs is on the volume.
use_kept() {
  use ssd
  export SIMEE_STATE_DIR=$root/ssd/state ANDROID_AVD_HOME=$root/ssd/avd
  mkdir -p "$SIMEE_STATE_DIR" "$ANDROID_AVD_HOME"
}
running() { pgrep -c -f -- '/emu -avd ' || true; }
names() { seq -f 'kept-%g' 1 "$1"; }
serial() {
  local s
  for s in $("$ANDROID_HOME/platform-tools/adb" devices | sed -n 's/^\(emulator-[0-9]*\).*/\1/p'); do
    [ "$("$ANDROID_HOME/platform-tools/adb" -s "$s" emu avd name | head -1 | tr -d '\r')" != "$1" ] || echo "$s"
  done
}
# mount NAME DEVICE: makes a file system only on a device that has nothing on it.
mount_at() {
  local kind
  kind=$(sudo blkid -p -s TYPE -o value "$2") || [ $? = 2 ] || fail "can't read what is on $2"
  case $kind in
    "") sudo mkfs.ext4 -q -E nodiscard "$2" ;;
    ext4) ;;
    *) fail "$2 holds $kind, which isn't this script's" ;;
  esac
  sudo mkdir -p "$root/$1"
  sudo mount -o noatime "$2" "$root/$1"
  sudo chown "$(id -u):$(id -g)" "$root/$1"
}

case ${1:?what to do} in
  prepare)
    shift
    sudo apt-get -o DPkg::Lock::Timeout=300 update -q
    sudo apt-get -o DPkg::Lock::Timeout=300 install -yq --no-install-recommends \
      libx11-6 libxcb1 libpulse0 libgl1 libxkbfile1 libx11-xcb1 python3 procps curl
    [ -e /dev/kvm ] || fail "no /dev/kvm: is nested virtualization on?"
    sudo chmod 666 /dev/kvm
    for v in "$@"; do
      device=${v#*=}
      if [ "${device#vol-}" != "$device" ]; then
        device=/dev/disk/by-id/nvme-Amazon_Elastic_Block_Store_${device/-/}
        for _ in $(seq 60); do
          [ ! -e "$device" ] || break
          sleep 2
        done
      fi
      [ -e "$device" ] || fail "${v%%=*}: no $device"
      mount_at "${v%%=*}" "$device"
    done
    # The instance's own drive, which is empty each time; the first one where there are several. Not where the
    # caller gave another: a GitHub runner can be an EC2 instance too, with its own use for the drive.
    if ! mountpoint -q "$root/nvme"; then
      own=$(find /dev/disk/by-id -name 'nvme-Amazon_EC2_NVMe_Instance_Storage_*' ! -name '*-part*' ! -name '*_1' | sort | head -1)
      [ -n "$own" ] || fail "this instance has no drive of its own"
      mount_at nvme "$own"
    fi
    {
      uname -a
      lscpu
      free -g
      lsblk -o NAME,SIZE,TYPE,FSTYPE,MOUNTPOINT,MODEL,ROTA
      simee --version
    } >"$out/host.txt"
    use ssd
    if [ ! -x "$ANDROID_HOME/platform-tools/adb" ]; then
      simee tooling setup --platform android --plan --json >"$out/plan.json"
      simee tooling setup --platform android --plan-token \
        "$(python3 -I -c 'import json, sys; print(json.load(open(sys.argv[1]))["plan_token"])' "$out/plan.json")"
    fi
    for v in "$root"/*; do
      if [ "$v" != "$root/ssd" ] && mountpoint -q "$v" && [ ! -d "$v/sdk" ]; then cp -a "$root/ssd/sdk" "$v/sdk"; fi
    done
    ;;
  measure)
    use "$2"
    # Whatever the copies and the last run left to write isn't this run's.
    sync
    scripts/ci/shutdown-all.sh "$bin/simee" "$out/$2" times "$3" "$4"
    ;;
  arm)
    use_kept
    devices=$2
    if [ ! -d "$ANDROID_AVD_HOME/kept-1.avd" ]; then
      simee create kept-1 --platform android --system-image 36 --ram-mb 1536
      simee boot kept-1 --timeout 600
      sleep 15
      simee shutdown kept-1
      for ((i = 2; i <= devices; i++)); do simee clone kept-1 "kept-$i"; done
    fi
    sudo install -m 755 "$bin/simee" "$bin/emu" packaging/systemd/simee-spot-watch /usr/local/bin/
    sudo install -m 644 packaging/systemd/simee-devices.service packaging/systemd/simee-spot.service /etc/systemd/system/
    sudo mkdir -p /etc/systemd/system/simee-devices.service.d
    sudo tee /etc/systemd/system/simee-devices.service.d/here.conf >/dev/null <<EOF
[Service]
User=$(id -un)
Environment=HOME=$HOME SIMEE_STATE_DIR=$SIMEE_STATE_DIR ANDROID_AVD_HOME=$ANDROID_AVD_HOME ANDROID_HOME=$ANDROID_HOME
EOF
    sudo systemctl daemon-reload
    # shellcheck disable=SC2046 # one word per device
    simee boot-many $(names "$devices") -j 4 --timeout 900 --json >"$out/arm-boot.json"
    sudo systemctl start simee-devices.service simee-spot.service
    [ "$(running)" = "$devices" ] || fail "$(running) of $devices devices run"
    # A new word each time, written and not synced: the shutdown has to do that.
    word=$(cat /proc/sys/kernel/random/uuid)
    echo "$word" >"$root/ssd/word"
    sync "$root/ssd/word"
    for name in $(names "$devices"); do
      # shellcheck disable=SC2016 # the guest's shell expands it
      "$ANDROID_HOME/platform-tools/adb" -s "$(serial "$name")" shell "echo $word >/data/local/tmp/word"
    done
    echo "$devices devices wait for the notice"
    ;;
  watch)
    # To the caller's terminal and not to a file: writing to the volume here would sync the devices' files too.
    sudo journalctl -f -n 0 -o short-iso-precise -u simee-devices.service -u simee-spot.service &
    while :; do
      echo "$(date -u +%H:%M:%S) $(running) devices run"
      sleep 1
    done
    ;;
  takeover)
    use_kept
    devices=$2
    word=$(cat "$root/ssd/word")
    # shellcheck disable=SC2046 # one word per device
    simee boot-many $(names "$devices") -j 4 --timeout 900 --json >"$out/takeover-boot.json"
    lost=0
    for name in $(names "$devices"); do
      found=$("$ANDROID_HOME/platform-tools/adb" -s "$(serial "$name")" shell cat /data/local/tmp/word | tr -d '\r') || found=
      kept=yes
      [ "$found" = "$word" ] || { kept=no && lost=$((lost + 1)); }
      printf '%s\t%s\n' "$name" "$kept" | tee -a "$out/takeover.tsv"
    done
    simee shutdown --all --json >"$out/takeover-down.json"
    [ "$lost" = 0 ] || fail "$lost of $devices devices lost what was written before the notice"
    ;;
  *) fail "what is $1?" ;;
esac
