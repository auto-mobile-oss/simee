#!/usr/bin/env bash
# Android frame pacing under launcher swipes: emu against the SDK emulator, phone or tablet.
#
#   scripts/bench/android-frames.sh [--device phone|tablet] [--image DIR] [--arms "emu stock stock-gpu"]
#                                   [--settle S] [--runs N] [--port N] [--rounds N] [--quick] [--out DIR]
#
# One AVD of the device's size (phone 1080x2400@420, tablet 2560x1600@320; 4 vCPUs, 2 GB),
# deleted at the end; a second arm of one tool gets its own. Every arm boots it once uncounted (first-boot work isn't frame pacing).
# Each round then warm-boots it under every arm in turn (order alternating), lets it settle
# --settle s (60) and runs scripts/android-jank.sh --runs times (1): 10 app-drawer swipes up and
# down on the launcher, then the launcher's own `dumpsys gfxinfo`. Per run: janky frames (%),
# frame-time p50/p90/p99 (ms), frames rendered, and the emulator process tree's host CPU over the
# swipes. The SDK emulator boots with -no-snapshot-load.
#
# Arms: emu; stock (the SDK emulator with no -gpu, which on a Mac draws on the CPU); stock-gpu (the
# SDK emulator with -gpu host); or emu:K=V[,K=V] (an A/B arm of emu with environment settings).
# Default: "emu stock stock-gpu" on a Mac, "emu stock" elsewhere. The result names the renderer each arm ran.
# Defaults: --image system-images/android-36/google_apis/arm64-v8a, --port 5720.
# --quick: one round, --settle 20.
# Reproduces docs/benchmarks.md "Frame pacing". On Linux without KVM, emu runs the
# AVD (an x86_64 image) on simee's own x86-64 CPU. "Software mode through emu -avd"'s swipes ran in
# QEMU, which v0.6.0's emu was the last to have: BENCH_EMU=<its path> EMU_X86_BOARD=qemu. The note says which.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
device=phone
image=""
arms=$(android_arms)
settle=""
runs=1
port=5720
while [ $# -gt 0 ]; do
  case $1 in
    --device)
      device=$2
      shift 2
      ;;
    --image)
      image=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --settle)
      settle=$2
      shift 2
      ;;
    --runs)
      runs=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
case $device in
  phone) lcd=1080x2400@420 ;;
  tablet) lcd=2560x1600@320 ;;
  *) bench_die "--device is phone or tablet" ;;
esac
if [ -z "$image" ]; then
  if [ "$(uname -m)" = x86_64 ]; then image=system-images/android-36/default/x86_64; else image=system-images/android-36/google_apis/arm64-v8a; fi
fi
[ "$BENCH_QUICK" = 1 ] && settle=${settle:-20}
settle=${settle:-60}
android_env
image_dir "$image"
arms_ready "$arms"
android_port "$port"
bench_start android-frames
emu_ready
read -r -a arm_list <<<"$arms"
extra() { [ "$(arm_tool "$1")" = stock ] && echo -no-snapshot-load; }
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
avd="bench-frames-$$"
for a in $(arm_avds "$avd" "$arms"); do avd_create "$a" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd "$lcd"; done
BENCH_ROUND=0
cpus=""
for arm in "${arm_list[@]}"; do
  # shellcheck disable=SC2046
  android_boot "$arm" "$(arm_avd "$avd" "$arms" "$arm")" "$port" "$BENCH_WORK/first-${arm%%:*}.log" $(extra "$arm") && bench_log "$arm first boot ${BOOT_S}s (not counted)"
  cpu=$(guest_cpu "$BENCH_WORK/first-${arm%%:*}.log")
  [ -z "$cpu" ] || cpus+=" $(arm_label "$arm"): $cpu."
  android_stop "$BOOT_PID" "$port"
done

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  bench_round_start || break
  order=("${arm_list[@]}")
  if [ $((BENCH_ROUND % 2)) = 0 ]; then
    order=()
    for ((i = ${#arm_list[@]} - 1; i >= 0; i--)); do order+=("${arm_list[i]}"); done
  fi
  for arm in "${order[@]}"; do
    a=$(arm_label "$arm")
    # shellcheck disable=SC2046
    if ! android_boot "$arm" "$(arm_avd "$avd" "$arms" "$arm")" "$port" "$BENCH_WORK/boot-$BENCH_ROUND-${arm%%:*}.log" $(extra "$arm"); then
      bench_sample "$a" "janky frames, %" "no-boot"
      android_stop "$BOOT_PID" "$port"
      continue
    fi
    bench_renderer "$a" "$BENCH_WORK/boot-$BENCH_ROUND-${arm%%:*}.log"
    sleep "$settle"
    for _ in $(seq 1 "$runs"); do
      line=$(BENCH_CALL_TIMEOUT=${BENCH_JANK_TIMEOUT:-300} bench_jank "$BENCH_WORK/jank.log" "emulator-$port" "$BOOT_PID") || bench_log "$arm: android-jank.sh failed: $(tail -1 "$BENCH_WORK/jank.log" 2>/dev/null)"
      bench_log "$arm: $line"
      bench_sample "$a" "janky frames, %" "$(jank_field janky_pct "$line")"
      bench_sample "$a" "frame time p50, ms" "$(jank_field p50 "$line")"
      bench_sample "$a" "frame time p90, ms" "$(jank_field p90 "$line")"
      bench_sample "$a" "frame time p99, ms" "$(jank_field p99 "$line")"
      bench_sample "$a" "frames rendered" "$(jank_field frames "$line")"
      bench_sample "$a" "host CPU during the swipes, % of a core" "$(jank_field host_cpu_pct "$line")"
    done
    android_stop "$BOOT_PID" "$port"
  done
  bench_round_end
done
bench_finish "$ARM_LABELS" "Device: $device ($lcd), image $IMAGE_DIR (AVD created ${AVD_MODE:-fresh}), warm boots, ${settle} s settle, scripts/android-jank.sh.$cpus"
