#!/usr/bin/env bash
# The workspace's test build under each linker on one runner: cold, then every workspace crate
# rebuilt and every test binary relinked over warm dependencies.
set -euo pipefail
source .ci-speed/lib.sh
T=$RUNNER_TEMP/targets
mkdir -p "$T"
TIMINGS_ROOTS=("$T")
BUILD=(cargo nextest run --locked --workspace --cargo-profile ci --no-run --timings)
variant() {
  local name=$1 flags=$2
  export CARGO_TARGET_DIR=$T/$name
  if [ -n "$flags" ]; then export RUSTFLAGS=$flags; else unset RUSTFLAGS; fi
  t "cold-$name" "${BUILD[@]}"
  touch_workspace
  t "rebuild-$name" "${BUILD[@]}"
  touch_workspace
  t "rebuild2-$name" "${BUILD[@]}"
  ls "$T/$name/ci/deps" | wc -l
  rm -rf "${T:?}/$name"
}
variant lld ""
variant bfd "-Clinker-features=-lld"
variant mold "-Clinker-features=-lld -Clink-arg=-fuse-ld=mold"
variant lld-again ""
summary
