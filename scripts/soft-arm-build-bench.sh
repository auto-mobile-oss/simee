#!/usr/bin/env bash
# needs: gcc, binutils, cpio, python3, an arm64 Linux host
# Compares builds of `boot_kernel` (docs/research/arm64-translator.md) on simee's own arm64 interpreter, alternating
# them round by round on this one host: the kernel's boot to the reboot, and docs/research/arm64-translator/guest-bench.c
# as the kernel's /init (its user-code phase is a fixed instruction count). Prints one `NAME ROUND KIND VALUE` line each.
#
#   scripts/soft-arm-build-bench.sh <system-image-dir> <rounds> <name>=<boot_kernel>...
#
# Fails when a run doesn't finish. Numbers from a shared machine aren't benchmarks: say so beside them.
set -euo pipefail
cd "$(dirname "$0")/.."

image=${1:?usage: soft-arm-build-bench.sh <system-image-dir> <rounds> <name>=<boot_kernel>...}
rounds=${2:?usage: soft-arm-build-bench.sh <system-image-dir> <rounds> <name>=<boot_kernel>...}
shift 2
# `seq` of anything else is empty, and the run would pass having compared nothing.
[[ $rounds =~ ^[1-9][0-9]*$ ]] || {
  echo "rounds is a number from 1, not $rounds" >&2
  exit 1
}
dir=${SOFT_ARM_DIR:-$PWD/target/soft-arm-boot}/build-bench
rm -rf "$dir"
mkdir -p "$dir/root/dev"

gcc -O2 -static -Wall -o "$dir/root/bench" docs/research/arm64-translator/guest-bench.c
(cd "$dir/root" && find . | cpio -o -H newc --quiet) >"$dir/initrd.cpio"
# The loop of one unit, for counting its instructions (guest-bench.c: 2,000,000 rounds of it).
objdump -d --no-show-raw-insn "$dir/root/bench" >"$dir/bench.s" 2>/dev/null || true
cmdline=(console=ttyAMA0 "earlycon=pl011,0x9000000" panic=-1)

for round in $(seq "$rounds"); do
  for spec in "$@"; do
    name=${spec%%=*}
    boot=${spec#*=}
    log=$dir/$name-$round
    # The user-code phase: SCALE units of 2,000,000 rounds, host CPU and wall time from the guest's own markers.
    python3 -I scripts/soft-arm-bench.py --cpus "0-$(($(nproc) - 1))" --guests 1 --log "$log-bench.log" -- \
      env EMU_ARM_CPU=interpreter "$boot" "$image/kernel-ranchu" "$dir/initrd.cpio" 1 \
      "${cmdline[@]}" quiet rdinit=/bench SCALE=3 >"$log-bench.out"
    ms=$(sed -n 's/^RESULT cpu_ms_a_unit \([0-9.]*\) ms.*/\1/p' "$log-bench.out")
    echo "$name $round cpu_ms_a_unit ${ms:?no result in $log-bench.out}"
    # The boot of the image's own kernel and ramdisk: no disks, so init gives up and the guest resets.
    began=$(date +%s%N)
    EMU_ARM_CPU=interpreter timeout 900 "$boot" "$image/kernel-ranchu" "$image/ramdisk.img" 1 \
      "${cmdline[@]}" ignore_loglevel >"$log-boot.log" 2>&1 || true
    grep -aq "Run /init as init process" "$log-boot.log" || {
      echo "FAILED: $name's boot didn't start /init" >&2
      exit 1
    }
    echo "$name $round boot_ms $((($(date +%s%N) - began) / 1000000))"
  done
done
