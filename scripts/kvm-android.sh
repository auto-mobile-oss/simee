#!/usr/bin/env bash
# Boots an arm64 Android image under emu's KVM backend with no arm64 KVM hardware (#6224): KVM runs
# inside an emulated arm64 machine with EL2 (QEMU TCG), an Ubuntu rootfs built here holds emu, the SDK
# and an AVD, and its init boots the AVD and waits for sys.boot_completed.
#
#   scripts/kvm-android.sh [--api 36] [--tag default]
#
# Needs an arm64 Linux host with docker, qemu-system-aarch64, curl, dpkg-deb, mkfs.ext4, root (sudo)
# and about 15 GB free. Proves correctness only: nothing it times is worth publishing.
# Provisioning accepts the Android SDK License (https://developer.android.com/studio/terms) (#3029).
set -euo pipefail
cd "$(dirname "$0")/.."

api=36
tag=default
while [ $# -gt 0 ]; do
  case "$1" in
    --api) api=$2 && shift ;;
    --tag) tag=$2 && shift ;;
    *)
      echo "kvm-android: unknown option $1" >&2
      exit 2
      ;;
  esac
  shift
done
[ "$(uname -s)-$(uname -m)" = Linux-aarch64 ] || {
  echo "kvm-android: needs an arm64 Linux host" >&2
  exit 2
}

dir=${KVM_ANDROID_DIR:-$PWD/target/kvm-android}
timeout=${KVM_ANDROID_TIMEOUT:-3600}
rm -rf "$dir/rootfs" "$dir/disk.img"
mkdir -p "$dir/rootfs" "$dir/sdk" "$dir/avd"
export ANDROID_HOME=$dir/sdk ANDROID_SDK_ROOT=$dir/sdk ANDROID_AVD_HOME=$dir/avd
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
start=$SECONDS
phase() { echo "kvm-android: $1 done at $((SECONDS - start)) s"; }

cargo build --release --locked -p simee-emu
emu=${CARGO_TARGET_DIR:-$PWD/target}/release/emu
phase build
"$emu" -provision "$api" -tag "$tag" -abi arm64-v8a -create-avd kvm -no-golden
phase provision

# The kernel kvm-smoke.sh pins: KVM, virtio-blk, virtio-pci and ext4 are built in.
kernel_deb=linux-image-unsigned-6.8.0-31-generic_6.8.0-31.31_arm64.deb
kernel_sha=370c09d374978f7bd6b157adc8dfae9b4498d9a4ae24aa8068000f0c61a0273e
[ -f "$dir/$kernel_deb" ] ||
  curl -sSfL --retry 3 -o "$dir/$kernel_deb" "http://ports.ubuntu.com/ubuntu-ports/pool/main/l/linux/$kernel_deb"
echo "$kernel_sha  $dir/$kernel_deb" | sha256sum -c --quiet -
rm -rf "$dir/kernel"
dpkg-deb -x "$dir/$kernel_deb" "$dir/kernel"

# The guest host's userland: the libraries the renderer and lavapipe need (docs/android.md).
docker build -q -t simee-kvm-android - <<'DOCKER'
FROM ubuntu:24.04
RUN apt-get update -q && apt-get install -yq --no-install-recommends adb iproute2 libvulkan1 libx11-6 \
  libx11-xcb1 libxcb1 libxcb-dri3-0 libxcb-present0 libxcb-randr0 libxcb-shm0 libxcb-sync1 \
  libxcb-xfixes0 libxshmfence1
DOCKER
id=$(docker create simee-kvm-android)
docker export "$id" | sudo tar -x -C "$dir/rootfs"
docker rm "$id" >/dev/null

# Same paths inside as here: the AVD's ini and config name them.
sudo mkdir -p "$dir/rootfs$dir"
sudo cp -a "$dir/sdk" "$dir/avd" "$dir/rootfs$dir/"
sudo install -m 755 "$emu" "$dir/rootfs/usr/local/bin/emu"
sudo tee "$dir/rootfs/kvm-init" >/dev/null <<INIT
#!/bin/bash
mount -t proc proc /proc
mount -t sysfs sys /sys
mountpoint -q /dev || mount -t devtmpfs dev /dev
mkdir -p /dev/pts /dev/shm
mount -t devpts devpts /dev/pts
mount -t tmpfs tmpfs /dev/shm
mount -t tmpfs tmpfs /tmp
ip link set lo up
export HOME=/root ANDROID_HOME=$dir/sdk ANDROID_SDK_ROOT=$dir/sdk ANDROID_AVD_HOME=$dir/avd
# simee publishes no arm64 Linux adb yet (#2238), so the distro's.
adb=adb
ls -l /dev/kvm || echo "kvm-android host: no /dev/kvm"
emu -accel-check
emu -avd kvm -no-window -no-audio -no-snapshot -cores 4 -memory 2048 -show-kernel &
pid=\$!
verdict=FAIL
n=0
while [ -d /proc/\$pid ]; do
  if [ "\$(timeout 60 \$adb -s emulator-5554 shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then
    echo "kvm-android host: sys.boot_completed=1 after \$SECONDS s"
    \$adb -s emulator-5554 exec-out screencap -p >/tmp/screen.png && echo "kvm-android host: screenshot \$(stat -c %s /tmp/screen.png) bytes"
    verdict=PASS
    break
  fi
  n=\$((n + 1))
  [ \$((n % 12)) = 0 ] && echo "kvm-android host: still booting after \$SECONDS s"
  sleep 10
done
echo "kvm-android: \$verdict"
kill -INT \$pid 2>/dev/null
wait \$pid
sync
echo o >/proc/sysrq-trigger
sleep 60
INIT
sudo chmod 755 "$dir/rootfs/kvm-init"
truncate -s 24G "$dir/disk.img"
sudo mkfs.ext4 -q -F -d "$dir/rootfs" "$dir/disk.img"
sudo chown "$(id -u)" "$dir/disk.img"
sudo rm -rf "$dir/rootfs"
phase image

log=$dir/boot.log
image=$(ls "$dir"/kernel/boot/vmlinuz-*)
# pauth-impdef: QARMA pointer authentication is costly under TCG (#54).
sudo timeout "$timeout" qemu-system-aarch64 -M virt,virtualization=on,gic-version=3 -cpu max,pauth-impdef=on \
  -accel tcg,thread=multi -smp 4 -m 8192 -nographic -nic none -no-reboot -kernel "$image" \
  -drive "file=$dir/disk.img,format=raw,if=virtio,cache=unsafe" \
  -append "console=ttyAMA0 root=/dev/vda rw init=/kvm-init panic=-1" | tee "$log" || true
phase boot
grep -q "^kvm-android: PASS" "$log"
