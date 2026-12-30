#!/usr/bin/env bash
# needs: cargo
# Boots an arm64 Android system image on simee's own arm64 CPU (EMU_ARM_CPU=interpreter, #6233), which
# needs no hypervisor, and says how far the guest's console came.
#
#   scripts/soft-arm-boot.sh <system-image-dir> [seconds]
#
# The kernel and ramdisk come from the image, which is only read; there is no AVD and no disk, so
# Android's init has nothing to mount. Passes when the kernel started /init.
set -euo pipefail
cd "$(dirname "$0")/.."

image=${1:?usage: soft-arm-boot.sh <system-image-dir> [seconds]}
limit=${2:-600}
dir=${SOFT_ARM_DIR:-$PWD/target/soft-arm-boot}
mkdir -p "$dir"
log=$dir/boot.log

cargo build --release --locked -p simee-emu-vmm --example boot_kernel
boot=${CARGO_TARGET_DIR:-$PWD/target}/release/examples/boot_kernel

EMU_ARM_CPU=interpreter "$boot" "$image/kernel-ranchu" "$image/ramdisk.img" 1 \
  console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1 ignore_loglevel >"$log" 2>&1 &
pid=$!
echo "soft-arm-boot: pid $pid, up to $limit s, log $log"
start=$SECONDS
# It ends by itself when the guest resets (init can't go on without disks, and panic=-1).
while kill -0 "$pid" 2>/dev/null && [ $((SECONDS - start)) -lt "$limit" ]; do sleep 2; done
kill "$pid" 2>/dev/null || true
wait "$pid" 2>/dev/null || true
echo "soft-arm-boot: ran $((SECONDS - start)) s; the console's last lines:"
tail -60 "$log"
grep -q "Run /init as init process" "$log"
