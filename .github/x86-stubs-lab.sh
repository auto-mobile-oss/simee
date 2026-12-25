#!/usr/bin/env bash
# What .github/workflows/x86-stubs-lab.yml runs. Each lab branch has its own.
set -uo pipefail
failed=0
rustc -O --edition 2024 -o "$RUNNER_TEMP/flags" docs/research/x86-stubs-lab/flags.rs && "$RUNNER_TEMP/flags" || failed=1

# Links through the real generator and cache: this branch and the lab's start, with the same measuring test, in turn.
base=e5c61868ab3a42d49921db02b3b38c07f5f81957
git fetch -q --depth 1 origin "$base" || failed=1
git worktree add -q "$RUNNER_TEMP/base" "$base" && cp crates/emu-x86run/tests/speed.rs "$RUNNER_TEMP/base/crates/emu-x86run/tests/" \
  && cp crates/emu-x86run/tests/rig/mod.rs "$RUNNER_TEMP/base/crates/emu-x86run/tests/rig/"
export CARGO_TARGET_DIR="$PWD/target"
cargo test --locked --release -p simee-emu-x86run --test speed --no-run || failed=1
(cd "$RUNNER_TEMP/base" && CARGO_TARGET_DIR="$RUNNER_TEMP/base/target" cargo test --locked --release -p simee-emu-x86run --test speed --no-run) || failed=1
for round in 1 2 3; do
  for arm in branch base; do
    if [ $arm = base ]; then dir="$RUNNER_TEMP/base/target"; else dir="$CARGO_TARGET_DIR"; fi
    echo "=== $arm $round"
    "$(find "$dir/release/deps" -name 'speed-*' -type f -perm -u+x | head -1)" --ignored --nocapture --test-threads=1 speed_of_links 2>&1 | sed "s/^/$arm| /"
  done
done

# The crates' tests ran for this generator in run 51784229815.
if [ "${LAB_TESTS:-}" = 1 ]; then
  cargo test --locked --no-fail-fast -p simee-emu-x86gen -p simee-emu-x86cache -p simee-emu-x86run -p simee-emu-x86soft || failed=1
fi
python3 -I scripts/ci/fetch-sysimg-file.py google_apis/x86_64-36_r07.zip x86_64/kernel-ranchu \
  3f2c91f26b27e7c3a6f4a158383d7fb9a4cc87a2c321fc3ad77dc833b9e61a86 "$RUNNER_TEMP/kernel-ranchu"
EMU_X86_COUNT=1 SIMEE_X86_KERNEL="$RUNNER_TEMP/kernel-ranchu" cargo test --locked --profile dist \
  -p simee-emu-x86soft --test kernel -- --ignored --nocapture kernel_runs 2>&1 | grep -E " F |Translate:|begun|instructions in|arrivals|polls|returns|calls|jumps|test |panicked" || failed=1
exit $failed
