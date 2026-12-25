#!/usr/bin/env bash
# What .github/workflows/x86-stubs-lab.yml runs. Each lab branch has its own.
set -euo pipefail
rustc -O --edition 2024 -o "$RUNNER_TEMP/checks" docs/research/x86-stubs-lab/checks.rs
"$RUNNER_TEMP/checks"
cargo test --locked -p simee-emu-x86gen -p simee-emu-x86run -p simee-emu-x86soft --no-fail-fast || failed=1
for how in "0 1" "1 1" "2 0" "2 1"; do
  read -r groups far <<<"$how"
  echo "groups $groups, far $far"
  EMU_X86_GROUPS=$groups EMU_X86_FAR=$far timeout 300 cargo test --locked -p simee-emu-x86run --test generated || failed=1
done
timeout 300 env EMU_X86_PROGRAMS=10 cargo test --locked --profile dist -p simee-emu-x86run --test generated -- --nocapture neighbors || failed=1
timeout 300 env EMU_X86_GROUPS=2 EMU_X86_PROGRAMS=10 cargo test --locked --profile dist -p simee-emu-x86run --test generated -- --nocapture neighbors || failed=1
timeout 300 env EMU_X86_FAR=1 cargo test --locked -p simee-emu-x86soft --no-fail-fast || failed=1
for groups in 0 1 2 0 1 2; do
  echo "groups $groups"
  EMU_X86_GROUPS=$groups cargo test --locked --profile dist -p simee-emu-x86gen -- --ignored --nocapture speed_translate | grep -E 'a block|for a block' || failed=1
done
python3 -I scripts/ci/fetch-sysimg-file.py google_apis/x86_64-36_r07.zip x86_64/kernel-ranchu \
  3f2c91f26b27e7c3a6f4a158383d7fb9a4cc87a2c321fc3ad77dc833b9e61a86 "$RUNNER_TEMP/kernel-ranchu"
kernel() {
  env "$@" SIMEE_X86_KERNEL="$RUNNER_TEMP/kernel-ranchu" cargo test --locked --profile dist \
    -p simee-emu-x86soft --test kernel -- --ignored --nocapture kernel_runs || failed=1
}
for _ in 1 2 3 4 5 6 7 8 9; do
  for groups in 0 2; do
    for far in 0 1; do
      echo "groups $groups, far $far: $(kernel "EMU_X86_GROUPS=$groups" "EMU_X86_FAR=$far" 2>&1 | grep -E ' s, Counters|panicked' || true)"
    done
  done
done
kernel EMU_X86_COUNT=1 EMU_X86_LAB=1
[ -z "${failed:-}" ]
