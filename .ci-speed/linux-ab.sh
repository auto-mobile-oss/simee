#!/usr/bin/env bash
# The `linux` job's cargo steps as ci.yml has them (A), then the proposed steps (B), then A again,
# on one runner from main's restored dependency cache.
set -euo pipefail
source .ci-speed/lib.sh
F3=simee/openh264,simee/tls,simee/inspect
COV=(cargo llvm-cov nextest --locked --workspace --cargo-profile ci --no-report --hide-progress-bar --timings)

common() {
  t "clippy$1" cargo clippy --locked --all-targets --profile ci --timings -- -D warnings
  t "doc$1" env RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps --timings
}
baseline() {
  common "$1"
  t "clippy-openh264$1" cargo clippy --locked -p simee-encode -p simee-camera -p simee-emu-vmm -p simee-emu -p simee-api -p simee --all-targets --features openh264 --profile ci --timings -- -D warnings
  t "nextest-openh264$1" cargo nextest run --locked -p simee-encode -p simee-camera -p simee-api -p simee --features openh264 --cargo-profile ci --hide-progress-bar --timings
  t "clippy-tls$1" cargo clippy --locked -p simee-mcp --all-targets --features tls --profile ci --timings -- -D warnings
  t "nextest-tls$1" cargo nextest run --locked -p simee-mcp --features tls --cargo-profile ci --hide-progress-bar --timings
  t "clippy-inspect$1" cargo clippy --locked -p simee-netshape -p simee-api --all-targets --features simee-api/inspect --profile ci --timings -- -D warnings
  t "nextest-inspect$1" cargo nextest run --locked -p simee-netshape -p simee-api --features simee-api/inspect --cargo-profile ci --hide-progress-bar --timings
  t "llvm-cov$1" "${COV[@]}"
}
CLIPPY_F=(cargo clippy --locked --workspace --all-targets --features "$F3,simee-emu/openh264" --profile ci --timings -- -D warnings)
NEXTEST_F=(cargo nextest run --locked -p simee-encode -p simee-camera -p simee-api -p simee -p simee-mcp -p simee-netshape --features "$F3" --cargo-profile ci --hide-progress-bar --timings)
proposed() {
  common "$1"
  t "clippy-features$1" "${CLIPPY_F[@]}"
  t "nextest-features$1" "${NEXTEST_F[@]}"
  t "llvm-cov$1" "${COV[@]}"
}

baseline -A
# What main's cache would hold once the proposed steps had run there: build them once, untimed.
t prime-clippy-features "${CLIPPY_F[@]}"
t prime-nextest-features "${NEXTEST_F[@]}" --no-run
touch_workspace
proposed -B
touch_workspace
baseline -A2
summary
