#!/usr/bin/env bash
# What building and testing this workspace costs on this host: cold, warm and incremental, in wall
# and CPU seconds. For a cloud agent's VM (#454, docs/research/cloud-hosts.md), where the agent's
# loop is edit, build, test.
#
#   scripts/bench/cargo-host.sh [--rounds N] [--quick] [--no-test] [--out DIR] [--no-quiet-gate]
#
# A no-change rebuild (about 0.5 s) is not a measure: it is under the gate's noise budget at any
# round count. Each round, in a new empty CARGO_TARGET_DIR in the run's work directory (deleted after the round):
#   cold build       cargo test --no-run          (every dependency and crate)
#   warm incremental the same after touching crates/sim-core/src/lib.rs (a rebuild of what depends on it)
#   test run         cargo test                   (warm: runs the unit tests; none needs a device)
# The dependencies must already be downloaded (cargo fetch --locked); nothing is fetched here.
# --quick: one round, no test run. --no-test: skip the test run. A failing build or test run is
# recorded as failed, not as a time. The run needs free disk for one target directory (about 1 GB
# of debug build on this workspace, more with the desktop's; check `df`).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
run_tests=1
while [ $# -gt 0 ]; do
  case $1 in
    --no-test)
      run_tests=0
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 1 ] && run_tests=0
command -v cargo >/dev/null || bench_skip "no cargo"
bench_start cargo-host
touch_file=$BENCH_REPO/crates/sim-core/src/lib.rs
[ -f "$touch_file" ] || bench_die "$touch_file missing"

# step ARM CMD...: one timed command in the round's target dir; records wall and CPU seconds.
step() {
  local arm=$1 wall cpu rc
  shift
  read -r wall cpu rc <<<"$(cd "$BENCH_REPO" && CARGO_TARGET_DIR=$target cpu_timed "$@")"
  if [ "$rc" != 0 ]; then
    tail -5 "$BENCH_WORK/cpu_timed.log" >&2
    bench_sample "$arm" "wall s" failed
    return 1
  fi
  bench_sample "$arm" "wall s" "$wall"
  bench_sample "$arm" "CPU s" "$cpu"
}

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  target=$BENCH_WORK/target
  rm -rf "$target"
  step "cold build" cargo test --no-run --quiet --locked || continue
  touch "$touch_file"
  step "warm incremental" cargo test --no-run --quiet --locked
  [ "$run_tests" = 1 ] && step "test run" cargo test --quiet --locked
  rm -rf "$target"
done
bench_finish "cold build,warm incremental,test run" "cargo test --no-run in an empty target dir, then again after touching sim-core's lib.rs, and cargo test; wall seconds (which load and the VM's neighbors inflate) and CPU seconds."
