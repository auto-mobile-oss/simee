#!/usr/bin/env bash
# QEMU builds and settings compared under Android in software mode (x86_64 Linux, TCG): the same
# AVD booted warm on each arm in turn, idle and in use.
#
#   scripts/bench/qemu-arms.sh --arm NAME=QEMU[;cpu=FLAGS][;append=WORDS][;drop=WORDS][;accel=OPTS][;arg=ARG] [--arm ...]
#                              [--image DIR] [--memory MB] [--settle S] [--window S] [--port N] [--golden]
#                              [--phases LIST] [--perf DIR] [--emu BIN] [--simee BIN] [--latency BIN]
#                              [--shift N] [--rounds N] [--quick] [--no-quiet-gate] [--out DIR]
#
# An arm is a QEMU binary and, after `;`, edits to the command line emu gives it (qemu_wrap.py), so a
# CPU flag or a guest kernel argument is measured like a patch. One AVD (4 vCPUs, --memory MB,
# 720x1280@320) serves every arm; its first boot is uncounted (--golden starts it from the image's
# golden user data). Each round boots every arm once, and the order rotates by one each round
# (--shift N starts N places on, for parallel jobs). Always `EMU_X86_BOARD=qemu` and
# `-accel off`, so every host measures QEMU's TCG.
#
# Per boot (qemu_measure.py): seconds to sys.boot_completed and the CPU seconds they took; after
# --settle s (120), host cores over --window s (60) idle, split into the vCPU threads, the rest of
# QEMU, and emu with the renderer; launcher swipes and Settings scrolling (frames per second, frame
# time p50 and p90, janky frames, cores); Settings' start time; touch down to the first changed frame
# (with --latency, crates/sim-api/examples/input_latency.rs, and --simee); single guest operations
# (scripts/qemu/tcg-ops.c, tcg-pingpong.c); the wrong answers of scripts/qemu/tcg-coherence.c and
# mmstress's bad pages, which must be 0; memory, crashes
# and ANRs. --phases picks some of them. --perf DIR also records the host profile of the idle, swipe
# and scroll windows (needs perf and passwordless sudo; it costs a few percent, so profile in a run
# of its own). <out>/facts/ has what explains a row: the guest's clock source, interrupts, `info jit`.
#
# Compare arms only within one run: hosted runners differ. .github/workflows/qemu-arms.yml runs it
# there; docs/research/tcg-performance.md has the method and results. --quick: one round, short settles.
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"
arms=()
names=()
image=system-images/android-36/default/x86_64
memory=2048
settle=""
window=""
port=5760
phases=boot,idle,launcher,settings,tap,ops,stress,end
perf=""
latency=""
shift_by=0
AVD_GOLDEN=0
while [ $# -gt 0 ]; do
  case $1 in
    --arm)
      case ${2:-} in *=?*) ;; *) bench_die "--arm ${2:-}: expected NAME=QEMU[;edits]" ;; esac
      names+=("${2%%=*}")
      arms+=("${2#*=}")
      shift 2
      ;;
    --image | --memory | --settle | --window | --port | --phases | --perf | --latency | --emu | --simee | --shift)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --image) image=$2 ;;
        --memory) memory=$2 ;;
        --settle) settle=$2 ;;
        --window) window=$2 ;;
        --port) port=$2 ;;
        --phases) phases=$2 ;;
        --perf) perf=$2 ;;
        --latency) latency=$2 ;;
        --emu) BENCH_EMU=$2 ;;
        --simee) BENCH_SIMEE=$2 ;;
        --shift) shift_by=$2 ;;
        *) ;;
      esac
      shift 2
      ;;
    --golden)
      AVD_GOLDEN=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
n=${#arms[@]}
[ "$n" -gt 0 ] || bench_die "name at least one arm: --arm NAME=QEMU"
for a in "${names[@]}"; do
  case $a in
    '' | *[!A-Za-z0-9+._-]*) bench_die "arm name '$a': letters, digits and + . _ - only" ;;
    *) ;;
  esac
done
case $shift_by in '' | *[!0-9]*) bench_die "--shift $shift_by: a whole number" ;; *) ;; esac
if [ "$BENCH_QUICK" = 1 ]; then
  settle=${settle:-20}
  window=${window:-20}
fi
settle=${settle:-120}
window=${window:-60}
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then bench_skip "software mode is measured on x86_64 Linux"; fi
android_env
image_dir "$image"
android_port "$port"
bench_start qemu-arms
emu_ready
sock_dir
facts="$BENCH_OUT/facts"
mkdir -p "$facts" "$BENCH_OUT/logs"
[ -z "$perf" ] || mkdir -p "$perf"
for ((i = 0; i < n; i++)); do
  python3 -I "$BENCH_DIR/qemu_wrap.py" "$BENCH_WORK/qemu-$i" "$SOCK_DIR/mon" "${arms[i]}" || bench_die "arm ${names[i]}"
done
tools="$BENCH_WORK/tools"
mkdir -p "$tools"
gcc -O2 -static -fno-inline -o "$tools/tcg-ops" "$BENCH_REPO/scripts/qemu/tcg-ops.c" || bench_die "tcg-ops.c didn't build"
gcc -O2 -static -o "$tools/pingpong" "$BENCH_REPO/docs/research/tcg-pingpong.c" -lpthread || bench_die "tcg-pingpong.c didn't build"
gcc -O2 -static -o "$tools/mmstress" "$BENCH_REPO/docs/research/tcg-mmstress.c" || bench_die "tcg-mmstress.c didn't build"
gcc -O2 -static -o "$tools/tcg-coherence" "$BENCH_REPO/scripts/qemu/tcg-coherence.c" -lpthread || bench_die "tcg-coherence.c didn't build"
# On this CPU itself first: a wrong answer here is the test's fault, not a translator's.
"$tools/tcg-coherence" 0.3 >"$BENCH_OUT/logs/coherence-host.txt" || bench_die "tcg-coherence fails on the host: $(cat "$BENCH_OUT/logs/coherence-host.txt")"

# QEMU for every boot, the golden's too, which `emu -create-avd` makes itself (on the first arm's, as built).
export EMU_X86_BOARD=qemu EMU_QEMU="${arms[0]%%;*}"
avd="bench-qemu-$$"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory "$memory" -lcd 720x1280@320
BENCH_ROUND=0
android_boot "emu:EMU_QEMU=$BENCH_WORK/qemu-0" "$avd" "$port" "$BENCH_OUT/logs/first-boot.log" -accel off || bench_die "the first boot failed"
bench_log "first boot ${BOOT_S}s (not counted)"
sleep "$settle"
android_stop "$BOOT_PID" "$port"

csv=$(
  IFS=,
  echo "${names[*]}"
)
note="Image: $IMAGE_DIR, AVD 4 vCPUs, $memory MB, 720x1280, EMU_X86_BOARD=qemu -accel off; idle over ${window} s after ${settle} s; compare arms within this run only."
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for ((k = 0; k < n; k++)); do
    i=$(((k + BENCH_ROUND - 1 + shift_by) % n))
    a=${names[i]}
    tag="$a-$BENCH_ROUND"
    rm -f "$SOCK_DIR/mon" "$SOCK_DIR/api.sock"
    if ! android_boot "emu:EMU_QEMU=$BENCH_WORK/qemu-$i" "$avd" "$port" "$BENCH_OUT/logs/$tag.log" -accel off; then
      bench_sample "$a" "boot to sys.boot_completed, s" never
      android_stop "$BOOT_PID" "$port"
      continue
    fi
    bench_sample "$a" "boot to sys.boot_completed, s" "$BOOT_S"
    opt=()
    [ -z "$perf" ] || { mkdir -p "$perf/$tag" && opt+=(--perf "$perf/$tag"); }
    [ -z "$latency" ] || opt+=(--latency "$latency" --simee "${BENCH_SIMEE:-}")
    while IFS=$'\t' read -r metric value; do bench_sample "$a" "$metric" "$value"; done < <(
      python3 -I "$BENCH_DIR/qemu_measure.py" --adb "$BENCH_ADB" --serial "emulator-$port" --pid "$BOOT_PID" \
        --monitor "$SOCK_DIR/mon" --facts "$facts/$tag.json" --avd "$avd" --avd-dir "$BENCH_AVD_HOME/$avd.avd" \
        --ops "$tools/tcg-ops" --pingpong "$tools/pingpong" --mmstress "$tools/mmstress" --coherence "$tools/tcg-coherence" \
        --settle "$settle" --window "$window" --phases "$phases" ${opt[@]+"${opt[@]}"} 2>>"$BENCH_OUT/logs/$tag.measure.log"
    )
    # adb waits for a device that is gone, for as long as it takes.
    timeout 60 "$BENCH_ADB" -s "emulator-$port" logcat -d -b crash >"$BENCH_OUT/logs/$tag.crash.txt" 2>/dev/null
    android_stop "$BOOT_PID" "$port"
  done
  bench_checkpoint "$csv" "$note" >/dev/null
done
bench_finish "$csv" "$note"
