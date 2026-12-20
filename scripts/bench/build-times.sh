#!/usr/bin/env bash
# Build times of this checkout, in CPU-seconds and wall seconds (#206, docs/build.md).
#
#   scripts/bench/build-times.sh [--only "workspace desktop emu leaf core check ci ci4 inc-a11y ..."] [--rounds N]
#                                [--quick] [--out DIR] [--no-quiet-gate] [--dry-run]
#
# Clean builds: each round, a new empty CARGO_TARGET_DIR in the run's work directory (deleted
# after the build), then:
#   workspace  cargo test --no-run                 (the workspace's test build)
#   desktop    (cd desktop && cargo test --no-run)  (the desktop workspace: Rune's GPU stack)
#   emu        cargo build --release -p simee-emu         (the release emulator)
# Incremental builds: each round, a new target directory, an uncounted `cargo build --workspace`
# to warm it, then one timed `cargo build --workspace` after a one-line change (a comment
# appended to the file; the file is put back byte for byte, and its modification time too, when
# the build ends, fails or is interrupted):
#   leaf       apps/simee/src/main.rs              (a crate nothing depends on)
#   core       crates/sim-core/src/lib.rs          (every crate depends on it)
# The sim-core split's baseline (#2634, epic #2633; docs/build.md "sim-core split baseline"):
#   ci         cargo test --workspace --no-run --profile ci --timings        (CI's test build, all CPUs)
#   ci4        the same with -j 4                                            (CI's runner has 4 CPUs)
# Each also records, from the timings HTML (scripts/bench/cargo-timings.py): cargo's wall time,
# the critical path's length, and every simee-core unit's duration. BUILD_TIMES_TIMINGS_DIR=DIR
# keeps each round's HTML and its critical path (ci-round1.html, ci-round1.critical.txt) there;
# keep it outside the checkout.
#   inc-a11y, inc-body, inc-recording, inc-form_factor, inc-prototype
#              a warm `cargo test --workspace --no-run`, then one timed after a one-line change in
#              crates/sim-a11y/src/wire.rs, crates/sim-body/src/lib.rs, crates/sim-recording/src/lib.rs,
#              crates/sim-core/src/form_factor.rs (the first three moved out of sim-core in the split);
#              also records how many crates it compiled (cargo's "Compiling" lines);
#              inc-prototype changes crates/sim-prototype/src/lib.rs, the crate whose integration
#              tests are one binary (#1656)
# Whole check:
#   check      scripts/check.sh --all, warm        (an uncounted run first, then the timed one;
#                                                   --all so the steps don't depend on the diff)
# A file with uncommitted changes is refused: the run restores what it saw, but a measure of a
# working tree that is mid-edit isn't one anyone can reproduce.
# Per build: CPU-seconds (user + system of cargo and every child, from getrusage), which load
# doesn't inflate, and wall seconds, which it does: read wall times with the load the JSON
# records. The dependencies must already be downloaded (cargo fetch); nothing is fetched here
# beyond what cargo does on its own.
#
# Defaults: the six above, 3 rounds (ci, ci4 and the inc-* builds only when named). --quick: the workspace build only, one round. The host must be
# quiet first (scripts/bench/quiet.sh); --no-quiet-gate is for smoke runs, whose numbers aren't
# published. --dry-run: no gate, no build; changes and restores each file the incremental builds
# touch, checks it came back identical and prints the plan.
# Reproduces docs/benchmarks.md "Build times (local)" and docs/build.md.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
only=""
dry_run=0
while [ $# -gt 0 ]; do
  case $1 in
    --only)
      [ $# -ge 2 ] || bench_die "--only needs a list of builds"
      only=$2
      shift 2
      ;;
    --dry-run)
      dry_run=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 1 ] && only=${only:-workspace}
only=${only:-workspace desktop emu leaf core check}
for b in $only; do
  case $b in workspace | desktop | emu | leaf | core | check | ci | ci4 | inc-a11y | inc-body | inc-recording | inc-form_factor | inc-prototype) ;; *) bench_die "unknown build $b (workspace desktop emu leaf core check ci ci4 inc-a11y inc-body inc-recording inc-form_factor inc-prototype)" ;; esac
done
leaf_file=${BUILD_TIMES_LEAF_FILE:-$BENCH_REPO/apps/simee/src/main.rs}
core_file=${BUILD_TIMES_CORE_FILE:-$BENCH_REPO/crates/sim-core/src/lib.rs}
core_src=$BENCH_REPO/crates/sim-core/src
a11y_file=$BENCH_REPO/crates/sim-a11y/src/wire.rs
body_file=$BENCH_REPO/crates/sim-body/src/lib.rs
recording_file=$BENCH_REPO/crates/sim-recording/src/lib.rs
prototype_file=$BENCH_REPO/crates/sim-prototype/src/lib.rs
timings_dir=${BUILD_TIMES_TIMINGS_DIR:-}

# The files a run has changed, as "file|backup|mtime reference" lines in $edited. restore_all puts
# each back byte for byte and with its old modification time; it runs on every exit (the trap
# below, then bench_on_exit once bench_start has replaced the trap) and is safe to repeat.
edited=""
restore_all() {
  local file backup ref
  while IFS='|' read -r file backup ref; do
    [ -n "$file" ] || continue
    if [ -f "$backup" ]; then
      cp "$backup" "$file" && touch -r "$ref" "$file" && rm -f "$backup" "$ref"
    fi
  done <<<"$edited"
  edited=""
}
trap restore_all EXIT

# edit_file FILE NOTE: refuses a tracked file with uncommitted changes, saves FILE and its time,
# then appends a comment line, which changes its content and its modification time, so cargo
# rebuilds what depends on it.
edit_file() {
  local file=$1 note=$2 backup ref
  [ -f "$file" ] || bench_die "$file is missing"
  if git -C "$BENCH_REPO" ls-files --error-unmatch -- "$file" >/dev/null 2>&1 &&
    ! git -C "$BENCH_REPO" diff --quiet HEAD -- "$file"; then
    bench_die "$file has uncommitted changes; commit or stash them first"
  fi
  backup=$(mktemp "${TMPDIR:-/tmp}/build-times-backup.XXXXXX")
  ref=$(mktemp "${TMPDIR:-/tmp}/build-times-ref.XXXXXX")
  if ! { cp "$file" "$backup" && touch -r "$file" "$ref"; }; then bench_die "can't save $file"; fi
  edited="$edited$file|$backup|$ref"$'\n'
  printf '\n// build-times.sh: %s (temporary; the run puts the file back)\n' "$note" >>"$file"
}
# end_edit: puts every edited file back now.
end_edit() { restore_all; }

if [ "$dry_run" = 1 ]; then
  for f in "$leaf_file" "$core_file" "$a11y_file" "$body_file" "$recording_file" "$prototype_file" "$core_src/form_factor.rs"; do
    before=$(cksum <"$f") || bench_die "can't read $f"
    mtime=$(stat -c %Y "$f" 2>/dev/null || stat -f %m "$f")
    edit_file "$f" "dry run"
    [ "$(cksum <"$f")" != "$before" ] || bench_die "$f was not changed"
    if [ -n "${BUILD_TIMES_DRY_FAIL:-}" ]; then
      echo "build-times.sh: dry run: failing with $f edited, to test the restore" >&2
      exit 1
    fi
    end_edit
    [ "$(cksum <"$f")" = "$before" ] || bench_die "$f was not restored"
    [ "$(stat -c %Y "$f" 2>/dev/null || stat -f %m "$f")" = "$mtime" ] || bench_die "$f's modification time was not restored"
    echo "ok: $f changed and restored"
  done
  echo "plan: builds [$only], $BENCH_ROUNDS round(s); incremental builds change $leaf_file (leaf) and $core_file (core); check runs scripts/check.sh --all"
  exit 0
fi

command -v cargo >/dev/null || bench_skip "no cargo"
bench_start build-times
bench_on_exit restore_all

# timed ARM METRIC-PREFIX DIR CMD...: one build in $target, recorded as CPU and wall seconds.
timed() {
  local arm=$1 what=$2 dir=$3 wall cpu rc
  shift 3
  read -r wall cpu rc <<<"$(cd "$dir" && CARGO_TARGET_DIR=$target cpu_timed "$@")"
  if [ "$rc" != 0 ]; then
    tail -5 "$BENCH_WORK/cpu_timed.log" >&2
    bench_sample "$arm" "$what, CPU s" failed
    return 1
  fi
  bench_sample "$arm" "$what, CPU s" "$cpu"
  bench_sample "$arm" "$what, wall s" "$wall"
}

# warm DIR CMD...: the uncounted run that fills the target directory.
warm() {
  local dir=$1 wall cpu rc
  shift
  read -r wall cpu rc <<<"$(cd "$dir" && CARGO_TARGET_DIR=$target cpu_timed "$@")"
  [ "$rc" = 0 ] || tail -5 "$BENCH_WORK/cpu_timed.log" >&2
  return "$((rc))"
}

# incremental ARM FILE: a warm target, then one timed rebuild after a one-line change to FILE.
incremental() {
  local arm=$1 file=$2
  warm "$BENCH_REPO" cargo build --workspace --quiet || {
    bench_sample "$arm" "incremental build, CPU s" failed
    return 1
  }
  edit_file "$file" "$arm round $BENCH_ROUND"
  timed "$arm" "incremental build" "$BENCH_REPO" cargo build --workspace --quiet
  end_edit
}

# ci_build ARM JOBS: the CI profile's test build with --timings in the empty target dir: CPU and
# wall seconds as `timed` records them, then cargo's own view of the build from the HTML.
ci_build() {
  local arm=$1 jobs=$2 html key val what
  if [ -n "$jobs" ]; then
    timed "$arm" "clean test build" "$BENCH_REPO" cargo test --workspace --no-run --profile ci --timings -j "$jobs" --quiet || return 1
  else
    timed "$arm" "clean test build" "$BENCH_REPO" cargo test --workspace --no-run --profile ci --timings --quiet || return 1
  fi
  html=$target/cargo-timings/cargo-timing.html
  [ -f "$html" ] || {
    bench_sample "$arm" "critical path, s" failed
    return 1
  }
  while IFS=$'\t' read -r key val; do
    case $key in
      wall) bench_sample "$arm" "cargo timings wall, s" "$val" ;;
      unit_sum) bench_sample "$arm" "sum of unit durations, s" "$val" ;;
      critical_s) bench_sample "$arm" "critical path, s" "$val" ;;
      unit:*)
        what=${key#unit:}
        bench_sample "$arm" "$what, s" "$val"
        ;;
      *) ;;
    esac
  done < <(python3 -I "$BENCH_DIR/cargo-timings.py" "$html")
  if [ -n "$timings_dir" ]; then
    mkdir -p "$timings_dir" || bench_die "can't create $timings_dir"
    cp "$html" "$timings_dir/$arm-round$BENCH_ROUND.html"
    python3 -I "$BENCH_DIR/cargo-timings.py" "$html" | grep '^critical	' >"$timings_dir/$arm-round$BENCH_ROUND.critical.txt"
  fi
}

# incremental_test ARM FILE: a warm `cargo test --workspace --no-run`, then one timed after a
# one-line change to FILE; the crates it compiled are cargo's "Compiling" lines.
incremental_test() {
  local arm=$1 file=$2 n
  warm "$BENCH_REPO" cargo test --workspace --no-run --quiet || {
    bench_sample "$arm" "test build after a one-line change, CPU s" failed
    return 1
  }
  edit_file "$file" "$arm round $BENCH_ROUND"
  # No --quiet: its "Compiling" lines are what is counted.
  timed "$arm" "test build after a one-line change" "$BENCH_REPO" cargo test --workspace --no-run
  n=$(grep -c '^ *Compiling ' "$BENCH_WORK/cpu_timed.log" || true)
  end_edit
  bench_sample "$arm" "crates compiled" "$n"
}

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for b in $only; do
    target="$BENCH_WORK/target-$b"
    rm -rf "$target"
    case $b in
      workspace) timed "$b" "clean build" "$BENCH_REPO" cargo test --no-run --quiet ;;
      desktop) timed "$b" "clean build" "$BENCH_REPO/desktop" cargo test --no-run --quiet ;;
      emu) timed "$b" "clean build" "$BENCH_REPO" cargo build --release --quiet -p simee-emu ;;
      leaf) incremental "leaf incremental" "$leaf_file" ;;
      core) incremental "sim-core incremental" "$core_file" ;;
      ci) ci_build "ci clean" "" ;;
      ci4) ci_build "ci clean -j 4" 4 ;;
      inc-a11y) incremental_test "a11y change" "$a11y_file" ;;
      inc-body) incremental_test "body change" "$body_file" ;;
      inc-prototype) incremental_test "prototype change" "$prototype_file" ;;
      inc-recording) incremental_test "recording change" "$recording_file" ;;
      inc-form_factor) incremental_test "form_factor change" "$core_src/form_factor.rs" ;;
      check)
        if warm "$BENCH_REPO" scripts/check.sh --all; then
          timed "check" "warm" "$BENCH_REPO" scripts/check.sh --all
        else
          bench_sample "check" "warm, CPU s" failed
        fi
        ;;
      *) bench_die "unknown build $b" ;;
    esac
    rm -rf "$target"
  done
done
bench_finish "" "Clean builds into an empty CARGO_TARGET_DIR: workspace = cargo test --no-run, desktop = cd desktop && cargo test --no-run, emu = cargo build --release -p simee-emu. Incremental: cargo build --workspace in a warm target dir after a one-line change to apps/simee/src/main.rs (leaf) or crates/sim-core/src/lib.rs (sim-core). check = scripts/check.sh --all, warm. ci = cargo test --workspace --no-run --profile ci --timings into an empty target dir (ci clean -j 4: with -j 4). a11y/body/recording/form_factor change = cargo test --workspace --no-run in a warm target dir after a one-line change to crates/sim-a11y/src/wire.rs, crates/sim-body/src/lib.rs, crates/sim-recording/src/lib.rs or crates/sim-core/src/form_factor.rs."
