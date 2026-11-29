#!/usr/bin/env bash
# Cold builds on one runner, no restored cache: incremental on and off, sccache with a local disk
# cache (miss, then hit, then hits after an edit), and what `cargo doc` shares with clippy.
set -euo pipefail
source .ci-speed/lib.sh
T=$RUNNER_TEMP/targets
mkdir -p "$T"
BUILD=(cargo nextest run --locked --workspace --cargo-profile ci --no-run --timings)
TIMINGS_ROOTS=("$T")
size() { printf '%s\t%s\n' "$1" "$(du -sm "$2" | cut -f1)" | tee -a "$OUT/sizes-mb.tsv"; }
edit_core() { printf '\n#[allow(dead_code)]\nfn ci_speed_probe_%s() {}\n' "$1" >> crates/sim-core/src/lib.rs; }
edit_leaf() { printf '\n#[allow(dead_code)]\nfn ci_speed_probe_%s() {}\n' "$1" >> apps/simee/src/main.rs; }

export CARGO_TARGET_DIR=$T/base
t cold-base "${BUILD[@]}"
size target-base "$T/base"

export CARGO_TARGET_DIR=$T/incr
t cold-incr env CARGO_INCREMENTAL=1 CARGO_PROFILE_CI_INCREMENTAL=true "${BUILD[@]}"
size target-incr "$T/incr"

export SCCACHE_DIR=$RUNNER_TEMP/sccache SCCACHE_CACHE_SIZE=20G
export CARGO_TARGET_DIR=$T/sc-miss
t cold-sccache-miss env RUSTC_WRAPPER=sccache "${BUILD[@]}"
sccache --show-stats | tee "$OUT/sccache-after-miss.txt"
size sccache-dir "$SCCACHE_DIR"
rm -rf "$T/sc-miss"
sccache --zero-stats > /dev/null
export CARGO_TARGET_DIR=$T/sc-hit
t cold-sccache-hit env RUSTC_WRAPPER=sccache "${BUILD[@]}"
sccache --show-stats | tee "$OUT/sccache-after-hit.txt"
rm -rf "$T/sc-hit"

# A pull request that touches only the CLI (a leaf): today every workspace crate rebuilds over
# warm dependencies (rebuild-all-base); with sccache over the same warm dependencies only the
# CLI misses (hybrid-leaf); with sccache alone everything is fetched (sccache-only-leaf).
edit_leaf 1
export CARGO_TARGET_DIR=$T/base
touch_workspace
t rebuild-all-base "${BUILD[@]}"
touch_workspace
sccache --zero-stats > /dev/null
t hybrid-leaf env RUSTC_WRAPPER=sccache "${BUILD[@]}"
sccache --show-stats | tee "$OUT/sccache-hybrid-leaf.txt"
export CARGO_TARGET_DIR=$T/sc-leaf
t sccache-only-leaf env RUSTC_WRAPPER=sccache "${BUILD[@]}"
rm -rf "$T/sc-leaf"

# A pull request that touches sim-core (the root): everything downstream misses.
edit_core 1
export CARGO_TARGET_DIR=$T/base
touch_workspace
sccache --zero-stats > /dev/null
t hybrid-core env RUSTC_WRAPPER=sccache "${BUILD[@]}"
sccache --show-stats | tee "$OUT/sccache-hybrid-core.txt"
# Incremental's best case: the same target directory survives, one more edit to sim-core.
edit_core 2
t edit-core-base "${BUILD[@]}"
export CARGO_TARGET_DIR=$T/incr
t edit-core-incr-first env CARGO_INCREMENTAL=1 CARGO_PROFILE_CI_INCREMENTAL=true "${BUILD[@]}"
edit_core 3
t edit-core-incr env CARGO_INCREMENTAL=1 CARGO_PROFILE_CI_INCREMENTAL=true "${BUILD[@]}"
size target-incr-after "$T/incr"
rm -rf "$T/incr" "$T/base"
git checkout crates/sim-core/src/lib.rs apps/simee/src/main.rs

# clippy, then rustdoc in the dev profile (as ci.yml) and in the ci profile.
export CARGO_TARGET_DIR=$T/lint
t cold-clippy cargo clippy --locked --all-targets --profile ci --timings -- -D warnings
t doc-dev env RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps --timings
size target-lint-doc-dev "$T/lint"
rm -rf "$T/lint/doc" "$T/lint/debug"
t doc-ci env RUSTDOCFLAGS='-D warnings' cargo doc --locked --workspace --no-deps --profile ci --timings
size target-lint-doc-ci "$T/lint"
summary
{ echo; echo '```text'; cat "$OUT/sizes-mb.tsv"; for f in "$OUT"/sccache-*.txt; do echo "== $f"; grep -E 'Compile requests|Cache hits|Cache misses|Non-cacheable|Cache size|hits rate|Average' "$f"; done; echo '```'; } >> "$GITHUB_STEP_SUMMARY"
