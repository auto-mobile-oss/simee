#!/usr/bin/env bash
# The `lint-test` job's builds (no test runs, bar the VMM crates'), as ci.yml has them (A) and
# proposed (B), on one runner from main's restored dependency cache.
set -euo pipefail
source .ci-speed/lib.sh
packages=()
while read -r name; do
  [[ $name == simee-whep-tests ]] || packages+=(-p "$name")
done < <(sed -e 's/#.*//' -e 's/[[:space:]]//g' -e '/^$/d' .config/macos-tests.txt)
MAIN=(cargo nextest run --locked --cargo-profile ci --hide-progress-bar "${packages[@]}")
VMM=(cargo nextest run --locked --cargo-profile ci --hide-progress-bar -p simee-emu-vmm -p simee-emu-hvf -p simee-emu)
CLIPPY_F=(cargo clippy --locked --workspace --all-targets --features simee/tls,simee/inspect --profile ci --timings -- -D warnings)
NEXTEST_F=(cargo nextest run --locked -p simee-mcp -p simee-netshape -p simee-api --features simee-mcp/tls,simee-api/inspect --cargo-profile ci --hide-progress-bar --no-run --timings)

t clippy-A cargo clippy --locked --all-targets --profile ci --timings -- -D warnings
t clippy-tls-A cargo clippy --locked -p simee-mcp --all-targets --features tls --profile ci --timings -- -D warnings
t build-tls-A cargo nextest run --locked -p simee-mcp --features tls --cargo-profile ci --hide-progress-bar --no-run --timings
t clippy-inspect-A cargo clippy --locked -p simee-netshape -p simee-api --all-targets --features simee-api/inspect --profile ci --timings -- -D warnings
t build-inspect-A cargo nextest run --locked -p simee-netshape -p simee-api --features simee-api/inspect --cargo-profile ci --hide-progress-bar --no-run --timings
t build-main-A "${MAIN[@]}" --no-run --timings
t test-vmm-A "${VMM[@]}"

t prime-clippy-features "${CLIPPY_F[@]}"
t prime-build-features "${NEXTEST_F[@]}"
touch_workspace
t clippy-B cargo clippy --locked --all-targets --profile ci --timings -- -D warnings
t clippy-features-B "${CLIPPY_F[@]}"
t build-features-B "${NEXTEST_F[@]}"
t build-main-B "${MAIN[@]}" --no-run --timings
# The feature-on build in the main build's target directory and package selection instead.
t build-main-features-B "${MAIN[@]}" --features simee/tls,simee/inspect --no-run --timings

cat >> Cargo.toml <<'TOML'

[profile.ci.package.simee-emu-vmm]
opt-level = 0
[profile.ci.package.simee-emu-hvf]
opt-level = 0
[profile.ci.package.simee-emu]
opt-level = 0
TOML
touch_workspace
t build-main-O0 "${MAIN[@]}" --no-run --timings
t test-vmm-O0 "${VMM[@]}"
git checkout Cargo.toml
summary
