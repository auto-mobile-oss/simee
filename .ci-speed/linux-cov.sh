#!/usr/bin/env bash
# What coverage instrumentation and the VMM crates' opt-level 1 cost the workspace's test build,
# on one runner with warm dependencies.
set -euo pipefail
source .ci-speed/lib.sh
PLAIN=(cargo nextest run --locked --workspace --cargo-profile ci --hide-progress-bar)
COV=(cargo llvm-cov nextest --locked --workspace --cargo-profile ci --no-report --hide-progress-bar --timings)

t prime-plain "${PLAIN[@]}" --no-run
touch_workspace
t plain-build "${PLAIN[@]}" --no-run --timings
t plain-test "${PLAIN[@]}"
# The feature-on builds in the same target directory and package selection as the workspace
# build: only what is downstream of a feature rebuilds.
t plain-build-features "${PLAIN[@]}" --features simee/openh264,simee/tls,simee/inspect --no-run --timings
t cov "${COV[@]}"

# `cargo test` builds the VMM crates unoptimized (profile.test.package.*); the `ci` profile
# inherits dev's opt-level 1 for them. The same override for `ci`:
cat >> Cargo.toml <<'TOML'

[profile.ci.package.simee-emu-vmm]
opt-level = 0
[profile.ci.package.simee-emu-hvf]
opt-level = 0
[profile.ci.package.simee-emu]
opt-level = 0
TOML
touch_workspace
t plain-build-O0 "${PLAIN[@]}" --no-run --timings
t plain-test-O0 "${PLAIN[@]}"
t cov-O0 "${COV[@]}"
git checkout Cargo.toml
touch_workspace
t plain-build-2 "${PLAIN[@]}" --no-run --timings
t cov-2 "${COV[@]}"
summary
