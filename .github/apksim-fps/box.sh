#!/usr/bin/env bash
# The same comparison on a box without /dev/kvm and without GitHub Actions (a Fly machine): Ubuntu 24.04, root, bins/ and apks/ beside this checkout.
#   ROUNDS=3 REPLICA=0 ARMS="qemu soft apksim apksim-120" .github/apksim-fps/box.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
export RUNNER_TEMP=/bench ANDROID_HOME=/bench/sdk ANDROID_SDK_ROOT=/bench/sdk ANDROID_AVD_HOME=/ram/avd HOME=/root
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 EMU_TIMEOUT_MULTIPLIER=10 PREPARE=soft
export APKSIM_IMAGE=ghcr.io/aglose/apksim@sha256:fad05f9539a7f157572a1cad51b1016af860cbfc0a4ea34b68ae296387ddc819
export REPLICA=${REPLICA:-0}
export SETTINGS="{\"arms\": \"${ARMS:-qemu soft apksim apksim-120}\", \"rounds\": \"${ROUNDS:-3}\"}"
# The disks' copies in memory: a Fly disk's speed limit would be part of every boot.
mkdir -p /bench /ram
mountpoint -q /ram || mount -t tmpfs -o size=20g tmpfs /ram
mkdir -p "$ANDROID_AVD_HOME" /var/lib/docker
# A Fly machine's root is an overlay itself, which Docker's own overlays can't stand on.
mountpoint -q /var/lib/docker || mount -t tmpfs -o size=8g tmpfs /var/lib/docker
[ ! -e /dev/kvm ] || { echo "this box has /dev/kvm"; exit 1; }
lscpu | grep -E 'Model name|^CPU\(s\)|Hypervisor'; free -m; df -h / /ram
[ -f bins/emu ] || { echo "no bins/"; exit 1; }
chmod +x bins/*
echo "2efc30d608b6552a55aa129743120740b3ec8b9913cea4c3225db5563069e408  apks/apksim-testapp.apk" | sha256sum -c
pgrep dockerd || { (dockerd > /bench/dockerd.log 2>&1 &); for _ in $(seq 60); do docker info > /dev/null 2>&1 && break; sleep 1; done; }
docker pull -q "$APKSIM_IMAGE"
docker volume create apksim-cache
if [ ! -d "$ANDROID_AVD_HOME/bench.virgin" ]; then
  EMU_X86_BOARD=qemu bins/emu -provision 36 -tag default -abi x86_64 -accel off
  bins/emu -create-avd bench -sysdir system-images/android-36/default/x86_64 -no-golden -cores 4 -memory 2048 -lcd 720x1280@320
  bins/emu -provision-renderer
  bins/emu -provision-package 'build-tools;36.0.0'
  bins/emu -provision-package 'platforms;android-36'
  python3 -I .github/apksim-fps/release_apk.py apks/apksim-testapp.apk apks/apksim-testapp-release.apk "$ANDROID_HOME/build-tools/36.0.0" /bench/release-apk
  mv "$ANDROID_AVD_HOME/bench.avd" "$ANDROID_AVD_HOME/bench.virgin"
fi
"$ANDROID_HOME/platform-tools/adb" start-server
python3 .github/apksim-fps/fps.py
echo "BOX DONE"
