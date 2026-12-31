#!/usr/bin/env bash
# needs: cargo, gcc, cpio, python3, git; arm64 Linux, or macOS with Docker and --container
# What a trapped system call and a page fault cost arm64 guest user code that runs natively without
# KVM (crates/emu-arm64stub, #6234), for two versions of the stub and for no native code at all.
#
#   scripts/bench/arm64-trap.sh [--image DIR] [--before REV] [--arms "interpreted before traced traced-again"]
#                               [--calls N] [--fault-rounds N] [--container ID] [--build-only] [--no-build]
#                               [--rounds N] [--quick] [--no-quiet-gate] [--out DIR]
#
# Arms:
#   interpreted   this checkout's emu with guest user code interpreted (no EMU_ARM_NATIVE): no traps
#   before        native, with the stub of --before (default 5c2caede04: a signal handler in the stub)
#   traced        native, with this checkout's stub (ptrace)
#   traced-again  the same binaries as `traced`: what two arms that are the same differ by, the noise
#
# Two measures, each with the same measuring code for every arm:
#   stub   examples/stub_costs.rs `trap`: one call and one fault round trip between a stub and its
#          supervisor, in ns, with no emulator. Placed by the host's scheduler (unpinned), both on
#          one processor, or on two. Not in `interpreted`, which has no stub.
#   guest  docs/research/arm64-translator/guest-bench.c (ONLY=trap) as the /init of --image's kernel:
#          one getpid and one first touch of a page, in us by the guest's clock, on all of the host's
#          processors and on one. A native run counts as a sample only when emu says it trapped at
#          least every call and fault the guest made. Left out without --image (a directory with
#          kernel-ranchu, e.g. from `emu -provision 36 -tag default -abi arm64-v8a`).
#
# --rounds defaults to 5; the arms run in every round, each round starting one arm later. The noise
# budget is 0.10 (IQR / p50; scripts/bench/noise-budgets.tsv). Unpinned stub rows depend on which
# processors the scheduler picks: one over budget is given as a range, not as a row.
#
# --container ID runs every build and measurement with `docker exec` in that running Linux arm64
# container, which has this repository mounted at the same path, a Rust toolchain, gcc and cpio; the
# quiet gate and the host record stay this host's. A VM's numbers are never a docs/benchmarks.md row,
# nor are a hosted runner's outside "Shared hosted machines" (docs/research/bench-protocol.md).
# --build-only builds into target/arm64-trap and stops; --no-build measures what was built, so that
# a short quiet time is all measurement.
set -euo pipefail
. "$(dirname "$0")/lib.sh"

image=""
before=5c2caede04e5ff0eb2ee40fa7a3661143a70b666
arms="interpreted before traced traced-again"
calls=""
fault_rounds=2
container=""
build=1
measure=1
BENCH_ROUNDS=5
while [ $# -gt 0 ]; do
  case $1 in
    --image | --before | --arms | --calls | --fault-rounds | --container)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --image) image=$2 ;;
        --before) before=$2 ;;
        --arms) arms=$2 ;;
        --calls) calls=$2 ;;
        --fault-rounds) fault_rounds=$2 ;;
        --container) container=$2 ;;
        *) ;;
      esac
      shift 2
      ;;
    --build-only)
      measure=0
      shift
      ;;
    --no-build)
      build=0
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
calls=${calls:-$([ "$BENCH_QUICK" = 1 ] && echo 20000 || echo 100000)}
for arm in $arms; do
  case $arm in
    interpreted | before | traced | traced-again) ;;
    *) bench_die "no arm $arm" ;;
  esac
done

# How a command reaches the Linux host that measures: here, or in the container.
on_linux=()
if [ -n "$container" ]; then
  on_linux=(docker exec -w "$BENCH_REPO" "$container")
elif [ "$(uname -s)-$(uname -m)" != Linux-aarch64 ]; then
  bench_skip "needs an arm64 Linux host, or --container on a Mac"
fi
linux() { ${on_linux[@]+"${on_linux[@]}"} "$@"; }

work=$BENCH_REPO/target/arm64-trap
boot_args="console=ttyAMA0 earlycon=pl011,0x9000000 panic=-1 quiet rdinit=/bench"

# build_tree SOURCE NAME: stub_costs and, with --image, boot_kernel of the tree at SOURCE.
build_tree() {
  local target=$work/target-$2
  linux env "CARGO_TARGET_DIR=$target" CARGO_INCREMENTAL=0 cargo build --manifest-path "$1/Cargo.toml" --locked \
    --release -p simee-emu-arm64stub --example stub_costs
  mkdir -p "$work/bin/$2"
  linux cp "$target/release/examples/stub_costs" "$work/bin/$2/"
  [ -n "$image" ] || return 0
  linux env "CARGO_TARGET_DIR=$target" CARGO_INCREMENTAL=0 cargo build --manifest-path "$1/Cargo.toml" --locked \
    --profile dist -p simee-emu-vmm --example boot_kernel
  linux cp "$target/dist/examples/boot_kernel" "$work/bin/$2/"
}

if [ "$build" = 1 ]; then
  # A tree is named by its commit, so one extracted earlier holds the same files.
  full=$(git -C "$BENCH_REPO" rev-parse --verify -q "$before^{commit}") || {
    git -C "$BENCH_REPO" fetch -q --depth 1 origin "$before"
    full=$(git -C "$BENCH_REPO" rev-parse --verify "$before^{commit}")
  }
  old=$work/tree-$full
  mkdir -p "$old" "$work/bin" "$work/initrd/root/dev"
  git -C "$BENCH_REPO" archive "$full" | tar -x -C "$old"
  # The same measuring code against both stubs.
  cp "$BENCH_REPO/crates/emu-arm64stub/examples/stub_costs.rs" "$old/crates/emu-arm64stub/examples/"
  build_tree "$old" before
  build_tree "$BENCH_REPO" traced
  echo "$full" >"$work/bin/before.commit"
  # Without --image there is no guest part, whatever an earlier build left.
  rm -f "$BENCH_REPO/target/arm64-trap/initrd/initrd.cpio"
  if [ -n "$image" ]; then
    linux gcc -O2 -static -Wall -o "$work/initrd/root/bench" "$BENCH_REPO/docs/research/arm64-translator/guest-bench.c"
    # shellcheck disable=SC2016 # $1 is the inner shell's
    linux sh -c 'cd "$1/root" && find . | cpio -o -H newc --quiet >"$1/initrd.cpio"' sh "$work/initrd"
    cp "$image/kernel-ranchu" "$work/initrd/kernel"
  fi
fi
[ "$measure" = 1 ] || exit 0
[ -f "$work/bin/before.commit" ] || bench_die "nothing built in $work (run without --no-build)"
before_commit=$(cat "$work/bin/before.commit")
guest=0
[ -f "$work/initrd/initrd.cpio" ] && guest=1
[ -z "$image" ] || [ "$guest" = 1 ] || bench_die "--image with --no-build, but the guest's part wasn't built"

cpus=$(linux nproc)
[ "$cpus" -ge 2 ] || bench_skip "needs two processors"
BENCH_OR_RANGE="trap: *unpinned*"
if [ -n "$container" ]; then
  export BENCH_NOT_PUBLISHABLE="measured in a Linux VM under Docker: a research note, never a docs/benchmarks.md row"
elif [ -n "${GITHUB_ACTIONS:-}" ]; then
  export BENCH_NOT_PUBLISHABLE="a hosted runner (a shared VM): docs/benchmarks.md's Shared hosted machines only"
fi
bench_start arm64-trap

# run_stub ARM BINARY PLACEMENT LABEL
run_stub() {
  local out metric value
  out=$(linux "$2" trap "$3") || bench_die "$1: stub_costs trap $3 failed"
  while IFS=$'\t' read -r metric value; do
    case $metric in
      call_ns) bench_sample "$1" "trap: stub call round trip, $4, ns" "$value" ;;
      fault_ns) bench_sample "$1" "trap: stub page fault, $4, ns" "$value" ;;
      *) ;;
    esac
  done <<<"$out"
}

# run_guest ARM BINARY PROCESSORS SUFFIX [ENV...]
run_guest() {
  local arm=$1 boot=$2 cpuset=$3 suffix=$4 native out log parsed metric value unit
  shift 4
  native=()
  [ $# -gt 0 ] && native=(--native)
  log=$work/$arm-guest.log
  out=$work/$arm-guest.out
  # shellcheck disable=SC2086 # the kernel's arguments are separate words
  linux python3 -I "$BENCH_REPO/scripts/soft-arm-bench.py" --cpus "$cpuset" --log "$log" -- \
    env EMU_ARM_CPU=interpreter "$@" "$boot" "$work/initrd/kernel" "$work/initrd/initrd.cpio" 1 \
    $boot_args ONLY=trap "CALLS=$calls" "FAULT_ROUNDS=$fault_rounds" >"$out" || {
    cat "$out" >&2
    bench_die "$arm: the guest failed (log: $log)"
  }
  parsed=$(python3 -I "$BENCH_DIR/arm64-trap.py" guest "$out" --calls "$calls" --pages $((fault_rounds * 8192)) \
    ${native[@]+"${native[@]}"}) || {
    cat "$out" >&2
    bench_die "$arm: not a sample (log: $log)"
  }
  while IFS=$'\t' read -r metric value; do
    case $metric in *trapped) unit="" ;; *) unit=", us" ;; esac
    bench_sample "$arm" "trap: guest $metric$suffix$unit" "$value"
  done <<<"$parsed"
}

read -r -a order <<<"$arms"
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for ((i = 0; i < ${#order[@]}; i++)); do
    arm=${order[$(((i + BENCH_ROUND - 1) % ${#order[@]}))]}
    tree=traced
    [ "$arm" = before ] && tree=before
    native=(EMU_ARM_NATIVE=1)
    if [ "$arm" = interpreted ]; then
      native=()
    else
      run_stub "$arm" "$work/bin/$tree/stub_costs" unpinned unpinned
      run_stub "$arm" "$work/bin/$tree/stub_costs" one "one processor"
      run_stub "$arm" "$work/bin/$tree/stub_costs" two "two processors"
    fi
    if [ "$guest" = 1 ]; then
      run_guest "$arm" "$work/bin/$tree/boot_kernel" "0-$((cpus - 1))" "" ${native[@]+"${native[@]}"}
      run_guest "$arm" "$work/bin/$tree/boot_kernel" 0 ", one processor" ${native[@]+"${native[@]}"}
    fi
  done
done

note="before is $before_commit. Linux $(linux uname -r), $cpus processors, $(linux getconf PAGE_SIZE) byte pages${container:+, in a container}."
[ "$guest" = 1 ] && note="$note Guest kernel sha256 $(shasum -a 256 "$work/initrd/kernel" | cut -c1-12); $calls calls and $((fault_rounds * 8192)) first touches a sample."
BENCH_RESULT=$BENCH_OUT/$BENCH_NAME-$(date +%Y%m%d-%H%M%S).json
bench_finish "interpreted,before,traced,traced-again" "$note"
[ -z "${GITHUB_ACTIONS:-}" ] || python3 -I "$BENCH_DIR/arm64-trap.py" runner "$BENCH_RESULT"
