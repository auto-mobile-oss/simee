#!/usr/bin/env bash
# What .github/workflows/x86-stubs-lab.yml runs. Each lab branch has its own.
set -euo pipefail
for bench in docs/research/x86-stubs-lab/*.rs; do
  name=$(basename "$bench" .rs)
  [ "$name" = rig ] && continue
  rustc -O --edition 2024 -o "$RUNNER_TEMP/$name" "$bench"
  "$RUNNER_TEMP/$name"
done
# To count over a kernel's boot to its first program, 5 to 10 minutes:
#   python3 -I scripts/ci/fetch-sysimg-file.py google_apis/x86_64-36_r07.zip x86_64/kernel-ranchu \
#     3f2c91f26b27e7c3a6f4a158383d7fb9a4cc87a2c321fc3ad77dc833b9e61a86 "$RUNNER_TEMP/kernel-ranchu"
#   EMU_X86_COUNT=1 SIMEE_X86_KERNEL="$RUNNER_TEMP/kernel-ranchu" cargo test --locked --profile dist \
#     -p simee-emu-x86soft --test kernel -- --ignored --nocapture kernel_runs
