#!/usr/bin/env bash
# needs: cargo, gcc, cpio, python3, an arm64 Linux host
# Runs docs/research/arm64-translator/guest-bench.c as the /init of an arm64 image's kernel on
# simee's own arm64 CPU, with guest user code interpreted and native (EMU_ARM_NATIVE=1, #6234), and
# on the host itself; says each phase's time in the guest and the host CPU it took.
#
#   scripts/soft-arm-bench.sh <system-image-dir> [rounds]
#
# Fails when a run doesn't finish. Numbers from a shared machine aren't benchmarks.
set -euo pipefail
cd "$(dirname "$0")/.."

image=${1:?usage: soft-arm-bench.sh <system-image-dir> [rounds]}
rounds=${2:-3}
dir=${SOFT_ARM_DIR:-$PWD/target/soft-arm-boot}/bench
rm -rf "$dir"
mkdir -p "$dir/root/dev"

gcc -O2 -static -Wall -o "$dir/root/bench" docs/research/arm64-translator/guest-bench.c
(cd "$dir/root" && find . | cpio -o -H newc --quiet) >"$dir/initrd.cpio"
cargo build --profile dist --locked -p simee-emu-vmm --example boot_kernel
boot=${CARGO_TARGET_DIR:-$PWD/target}/dist/examples/boot_kernel

echo "== on the host"
SCALE=200 "$dir/root/bench" | tee "$dir/host.log" | grep -a '^RESULT'

# name, CPUs, guests at once, then the environment.
run() {
    local name=$1 cpus=$2 guests=$3 scale=$4
    shift 4
    echo "== $name: CPUs $cpus, $guests at once"
    python3 -I scripts/soft-arm-bench.py --cpus "$cpus" --guests "$guests" --log "$dir/$name.log" -- \
        env EMU_ARM_CPU=interpreter "$@" "$boot" "$image/kernel-ranchu" "$dir/initrd.cpio" 1 \
        console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1 quiet rdinit=/bench "SCALE=$scale"
}

all=0-$(($(nproc) - 1))
for round in $(seq "$rounds"); do
    run "interpreted-$round" "$all" 1 3
    run "native-$round" "$all" 1 200 EMU_ARM_NATIVE=1
done
# How long a side looks before it sleeps: never, the default, and without end.
run native-sleep "$all" 1 200 EMU_ARM_NATIVE=1 EMU_ARM_NATIVE_SPIN=0
run native-spin "$all" 1 200 EMU_ARM_NATIVE=1 EMU_ARM_NATIVE_SPIN=max
run native-long-spin "$all" 1 200 EMU_ARM_NATIVE=1 EMU_ARM_NATIVE_SPIN=200000
# One host CPU for everything.
run native-one-cpu 0 1 20 EMU_ARM_NATIVE=1
run native-sleep-one-cpu 0 1 20 EMU_ARM_NATIVE=1 EMU_ARM_NATIVE_SPIN=0
# Four busy vCPUs on the host's four CPUs: four guests of one each.
run four-interpreted "$all" 4 3
run four-native "$all" 4 200 EMU_ARM_NATIVE=1
run four-native-sleep "$all" 4 200 EMU_ARM_NATIVE=1 EMU_ARM_NATIVE_SPIN=0
