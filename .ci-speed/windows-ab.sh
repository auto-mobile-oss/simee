#!/usr/bin/env bash
# Windows builds everything cold on every run (no cache entry). The windows.yml steps' builds
# under: the dev profile as today, no debug info, rust-lld, both, and the build step in the test
# profile (so the VMM crates compile once, not at opt-level 1 and again at 0).
set -euo pipefail
source .ci-speed/lib.sh
T=$RUNNER_TEMP/t
mkdir -p "$T"
TIMINGS_ROOTS=("$T")
variant() {
  local name=$1
  shift
  export CARGO_TARGET_DIR=$T/$name
  t "build-$name" env "$@" cargo build --workspace --locked --timings
  t "testbuild-$name" env "$@" cargo test --workspace --locked --no-run --timings
  du -sm "$T/$name" | tee -a "$OUT/sizes-mb.tsv"
  rm -rf "${T:?}/$name"
}
export CARGO_TARGET_DIR=$T/base
t build-base cargo build --workspace --locked --timings
t clippy-base cargo clippy --locked --all-targets --timings -- -D warnings
t testbuild-base cargo test --workspace --locked --no-run --timings
du -sm "$T/base" | tee -a "$OUT/sizes-mb.tsv"
rm -rf "$T/base"
variant nodebug CARGO_PROFILE_DEV_DEBUG=false CARGO_PROFILE_TEST_DEBUG=false
variant lld CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld.exe
variant nodebug-lld CARGO_PROFILE_DEV_DEBUG=false CARGO_PROFILE_TEST_DEBUG=false CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER=rust-lld.exe
export CARGO_TARGET_DIR=$T/testprofile
t build-testprofile cargo build --workspace --locked --profile test --timings
t testbuild-testprofile cargo test --workspace --locked --no-run --timings
rm -rf "$T/testprofile"
variant base2
summary
