#!/usr/bin/env bash
# What a miss filled in Rust costs on work/x86-links, with work/x86-links-miss, and with the nested call of work/x86-stubs-lab-vector.
set -euo pipefail
if grep -q GenuineIntel /proc/cpuinfo; then echo "an Intel host: measured already"; exit 0; fi
for arm in base miss nested; do
  [ $arm = base ] || git apply .github/lab/$arm.patch
  bin=$(CARGO_TARGET_DIR=target/$arm cargo test --locked --release -p simee-emu-x86run --test speed --no-run --message-format json | jq -r 'select(.executable != null) | .executable' | grep /speed-)
  cp "$bin" "$RUNNER_TEMP/speed-$arm"
  [ $arm = base ] || git apply -R .github/lab/$arm.patch
done
for round in 1 2 3; do
  for arm in base miss nested; do
    "$RUNNER_TEMP/speed-$arm" --ignored --nocapture --test-threads 1 speed_of_a_filled_miss | grep cycles | sed "s/^/$round $arm: /"
  done
done
