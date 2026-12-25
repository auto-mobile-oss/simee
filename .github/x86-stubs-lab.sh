#!/usr/bin/env bash
# What .github/workflows/x86-stubs-lab.yml runs. Each lab branch has its own.
set -euo pipefail
python3 -I scripts/ci/fetch-sysimg-file.py google_apis/x86_64-36_r07.zip x86_64/kernel-ranchu \
  3f2c91f26b27e7c3a6f4a158383d7fb9a4cc87a2c321fc3ad77dc833b9e61a86 "$RUNNER_TEMP/kernel-ranchu"
export SIMEE_X86_KERNEL="$RUNNER_TEMP/kernel-ranchu"
cargo test --locked --profile dist -p simee-emu-x86soft --test kernel --no-run
kernel() {
  "$@" "$(ls -t target/dist/deps/kernel-* | grep -v '\.d$' | head -1)" --ignored --nocapture kernel_runs
}
echo "=== counted"
kernel env EMU_X86_COUNT=1 EMU_X86_TRACE_DUMP="$RUNNER_TEMP/window" 2>&1 | grep -v ' | ' | cut -c1-240
ls -l "$RUNNER_TEMP"/window-* || true
echo "=== profile"
sudo apt-get update -q > /dev/null
sudo apt-get install -qy linux-tools-common "linux-tools-$(uname -r)" > /dev/null
sudo sysctl -q kernel.perf_event_paranoid=-1 kernel.kptr_restrict=0 kernel.perf_event_max_sample_rate=20000
kernel perf record -q -F 9973 -e cpu-clock -o "$RUNNER_TEMP/perf.data" 2>&1 | grep -v ' | ' | cut -c1-240 || true
perf report -i "$RUNNER_TEMP/perf.data" -F sample,comm,dso,sym --stdio 2>/dev/null | grep -v '^#' | head -40 | cut -c1-160 || true
for stub in miss indirect; do
  echo "=== annotate $stub"
  perf annotate -i "$RUNNER_TEMP/perf.data" --stdio -s "simee_x86run_$stub" 2>/dev/null | cut -c1-120 | head -170 || true
done
if [ -f docs/research/x86-stubs-lab/ways.rs ]; then
  echo "=== ways"
  rustc -O --edition 2024 -o "$RUNNER_TEMP/ways" docs/research/x86-stubs-lab/ways.rs
  "$RUNNER_TEMP/ways" "$RUNNER_TEMP"/window-*.bin
fi
