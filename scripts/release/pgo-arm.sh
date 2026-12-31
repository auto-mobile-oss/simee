#!/usr/bin/env bash
# needs: cargo, rustup, python3, an arm64 Linux host
# `emu` (and the `boot_kernel` example the benchmarks run) for arm64 Linux, built with a profile of an arm64 kernel boot on
# simee's own arm64 interpreter (docs/research/arm64-build-settings.md), a step at a time:
#
#   pgo-arm.sh plain                # the same build without a profile: the one to compare with, and what ships when anything fails
#   pgo-arm.sh counters             # a build that counts what it runs
#   pgo-arm.sh train <image-dir>    # boots the image's kernel and ramdisk with it, and merges the profile
#   pgo-arm.sh build                # the build with the profile; fails when the compiler couldn't use enough of it
#
# $PGO_LTO is `thin` (`dist`'s own) or `fat`. Every build is one cargo command that differs only in RUSTFLAGS, which cargo leaves
# out of what names a function (pgo.sh), and in one binary and one example, so `emu` and `boot_kernel` share the crates' copies.
# The results are at target/pgo-arm-<lto>/<kind>/<target>/dist/emu and .../dist/examples/boot_kernel.
set -euo pipefail
cd "$(dirname "$0")/../.."

target=${PGO_TARGET:-$(rustc -vV | sed -n 's/^host: //p')}
lto=${PGO_LTO:-thin}
work=${PGO_DIR:-$PWD/target/pgo-arm-$lto}
profile=$work/interpreter.profdata
# How long the training boot may take, counting instruments. Uninstrumented, the kernel's boot takes well under a minute.
limit=${PGO_BOOT_LIMIT:-900}

die() {
  echo "pgo-arm.sh: $*" >&2
  exit 1
}

case $lto in thin | fat) ;; *) die "PGO_LTO is thin or fat, not $lto" ;; esac

llvm_profdata() {
  "$(rustc --print sysroot)/lib/rustlib/$target/bin/llvm-profdata" "$@"
}

# emu_build <target directory> [cargo's arguments]
emu_build() {
  local dir=$1
  shift
  # Timed: the cost in CI time is part of what the profile is worth.
  local began=$SECONDS
  CARGO_PROFILE_DIST_LTO=$lto CARGO_TARGET_DIR=$dir cargo build --locked --profile dist --target "$target" \
    -p simee-emu -p simee-emu-vmm --bin emu --example boot_kernel --features simee-emu/openh264 "$@"
  echo "pgo-arm.sh: built in $((SECONDS - began)) s (lto $lto, $dir)"
}

use_profile="-Cprofile-use=$profile -Cllvm-args=-pgo-warn-missing-function -Cllvm-args=-no-pgo-warn-mismatch-comdat-weak=false"

train() {
  local image=${1:?usage: pgo-arm.sh train <image-dir>}
  local boot=$work/counters/$target/dist/examples/boot_kernel log=$work/train.log
  [ -x "$boot" ] || die "no counting build: run counters first"
  rm -rf "$work/raw" "$profile"
  mkdir -p "$work/raw"
  local began=$SECONDS
  # One CPU, the interpreter: what a boot without KVM runs. The guest ends itself (init has no disks, panic=-1 resets).
  EMU_ARM_CPU=interpreter LLVM_PROFILE_FILE="$work/raw/%p-%m.profraw" timeout "$limit" \
    "$boot" "$image/kernel-ranchu" "$image/ramdisk.img" 1 console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1 ignore_loglevel >"$log" 2>&1 || true
  echo "pgo-arm.sh: the training boot took $((SECONDS - began)) s"
  grep -aq "Run /init as init process" "$log" || {
    tail -n 30 "$log" | cut -c1-300 >&2
    die "the kernel didn't start /init"
  }
  ls "$work"/raw/*.profraw >/dev/null 2>&1 || die "the counting build wrote no profile"
  llvm_profdata merge -o "$profile" "$work"/raw/*.profraw
  ls -l "$profile"
}

build() {
  [ -s "$profile" ] || die "no profile"
  local messages=$work/build.json
  RUSTFLAGS=$use_profile emu_build "$work/use" --message-format=json >"$messages"
  llvm_profdata show --all-functions --counts "$profile" >"$work/profile.txt"
  PROFILE_DROPPED_CRATE=simee_emu_a64interp python3 -I scripts/release/profile-dropped.py "$work/profile.txt" "$messages"
}

case "${1:-}" in
  plain) emu_build "$work/plain" ;;
  counters) RUSTFLAGS="-Cprofile-generate=$work/other" emu_build "$work/counters" ;;
  train) train "${2:-}" ;;
  build) build ;;
  *) die "usage: pgo-arm.sh plain|counters|train <image-dir>|build" ;;
esac
