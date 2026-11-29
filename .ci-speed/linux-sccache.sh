#!/usr/bin/env bash
# sccache with a local disk cache, in the one target directory CI uses (sccache keys on
# CARGO_* variables, CARGO_TARGET_DIR among them): a miss, a hit into an empty target, and what
# it hits when only the workspace's sources look changed, as on a pull request.
set -euo pipefail
source .ci-speed/lib.sh
BUILD=(cargo nextest run --locked --workspace --cargo-profile ci --no-run --timings)
CLIPPY=(cargo clippy --locked --all-targets --profile ci --timings -- -D warnings)
export SCCACHE_DIR=$RUNNER_TEMP/sccache SCCACHE_CACHE_SIZE=20G
stats() {
  sccache --show-stats > "$OUT/sccache-$1.txt"
  grep -E '^(Compile requests|Cache hits|Cache misses|Non-cacheable calls|Cache size) ' "$OUT/sccache-$1.txt" | sed "s/^/$1: /" || true
  sccache --zero-stats > /dev/null
}
size() { printf '%s\t%s\n' "$1" "$(du -sm "$2" | cut -f1)" | tee -a "$OUT/sizes-mb.tsv"; }
edit() { printf '\n#[allow(dead_code)]\nfn ci_speed_probe_%s() {}\n' "$2" >> "$1"; }

t cold-plain "${BUILD[@]}"
rm -rf target
export RUSTC_WRAPPER=sccache
t cold-miss "${BUILD[@]}"
stats cold-miss
size sccache-dir-test-build "$SCCACHE_DIR"
rm -rf target
t cold-hit "${BUILD[@]}"
stats cold-hit
touch_workspace
t touched-hit "${BUILD[@]}"
stats touched-hit
edit apps/simee/src/main.rs 1
touch_workspace
t leaf-edit "${BUILD[@]}"
stats leaf-edit
edit crates/sim-core/src/lib.rs 1
touch_workspace
t core-edit "${BUILD[@]}"
stats core-edit
unset RUSTC_WRAPPER
touch_workspace
t touched-plain "${BUILD[@]}"

t clippy-plain "${CLIPPY[@]}"
touch_workspace
t clippy-touched-plain "${CLIPPY[@]}"
export RUSTC_WRAPPER=sccache
touch_workspace
t clippy-touched-miss "${CLIPPY[@]}"
stats clippy-miss
touch_workspace
t clippy-touched-hit "${CLIPPY[@]}"
stats clippy-hit
size sccache-dir-all "$SCCACHE_DIR"
git checkout crates/sim-core/src/lib.rs apps/simee/src/main.rs
summary
{ echo; echo '```text'; cat "$OUT/sizes-mb.tsv"; for f in "$OUT"/sccache-*.txt; do echo "== $f"; grep -E '^(Compile requests|Cache hits|Cache misses|Non-cacheable calls|Cache size) ' "$f" || true; done; echo '```'; } >> "$GITHUB_STEP_SUMMARY"
