#!/usr/bin/env bash
# Android boot: emu against the SDK emulator on one new AVD, cold and warm.
#
#   scripts/bench/android-boot.sh [--image DIR | --api N [--tag TAG] [--abi ABI]] [--cores N] [--ram MB]
#                                 [--lcd WxH@DPI] [--arms "emu stock stock-gpu"] [--snapshot]
#                                 [--port N] [--rounds N] [--quick] [--out DIR]
#
# Each round creates an AVD (emu -create-avd, --cores vCPUs (4), --ram MB (2048)) and boots it with
# scripts/android-bench.sh, the arms' order alternating from round to round:
#   cold   each arm's first boot of the new AVD (emu formats and encrypts its own /data; the SDK
#          emulator creates its userdata-qemu.img)
#   warm   a later boot of the same AVD; the SDK emulator with -no-snapshot-load, so both do a full
#          boot (emu has no snapshots)
# then deletes the AVD. Per boot: seconds from launch until adb lists the device and until
# sys.boot_completed, the process tree's peak RSS; on warm boots also android-bench.sh's guest CPU
# microbenchmarks (a 100k-iteration shell loop, 4 parallel md5sums of 64 MiB) and `adb shell echo`.
# --snapshot adds the SDK emulator restoring its quickboot snapshot (one boot that saves it, then
# the measured boot), for reference.
#
# Arms: emu; stock (the SDK emulator with no -gpu, which on a Mac draws on the CPU); stock-gpu (the
# SDK emulator with -gpu host); or emu:K=V[,K=V] for an A/B arm of emu with EMU_* settings (android-bench.sh
# passes only EMU_* and SIMEE_RENDERER_SOURCE through), e.g. --arms "emu:EMU_VCPU_WAKE=targeted emu:EMU_VCPU_WAKE=none".
# Default: "emu stock stock-gpu" on a Mac, "emu stock" elsewhere. A second arm of one tool gets an AVD
# of its own, so its cold boot is a first boot too. The result names the renderer each arm ran.
# On x86_64 Linux emu runs the guest on its own board, on KVM or without it on simee's own CPU;
# v0.6.0's emu, the last one with QEMU (BENCH_EMU=<its path>), measures it in QEMU with EMU_X86_BOARD=qemu in
# the environment or an arm emu:EMU_X86_BOARD=qemu. The result's note says what ran it.
#
# --api N picks system-images/android-N/TAG/ABI (--tag default, --abi the host's: x86_64 on an
# x86_64 host, else arm64-v8a) in place of --image.
#
# Defaults: --image system-images/android-36/google_apis/arm64-v8a, --port 5720 (adb 5721).
# Needs the SDK emulator for the stock arm and an installed image. Results: bench/results/.
# Reproduces docs/benchmarks.md "Android: emu against the SDK emulator" and its API 29 table
# (--image system-images/android-29/default/arm64-v8a --lcd 720x1280@320).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/google_apis/arm64-v8a
lcd=""
arms=$(android_arms)
snapshot=0
port=5720
api=""
tag=default
abi=""
cores=4
ram=2048
while [ $# -gt 0 ]; do
  case $1 in
    --image)
      image=$2
      shift 2
      ;;
    --lcd)
      lcd=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --snapshot)
      snapshot=1
      shift
      ;;
    --api)
      api=$2
      shift 2
      ;;
    --tag)
      tag=$2
      shift 2
      ;;
    --abi)
      abi=$2
      shift 2
      ;;
    --cores)
      cores=$2
      shift 2
      ;;
    --ram)
      ram=$2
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
for v in cores ram; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a number" ;; *) ;; esac
done
if [ -n "$api" ]; then
  case $api in *[!0-9.]*) bench_die "--api $api: expected an API level such as 35" ;; *) ;; esac
  case $tag in '' | *[!a-z0-9_]*) bench_die "--tag $tag: expected an image tag such as default or google_apis" ;; *) ;; esac
  if [ -z "$abi" ]; then
    case $(uname -m) in x86_64 | amd64) abi=x86_64 ;; *) abi=arm64-v8a ;; esac
  fi
  case $abi in x86_64 | arm64-v8a) ;; *) bench_die "--abi $abi: expected x86_64 or arm64-v8a" ;; esac
  image=system-images/android-$api/$tag/$abi
fi
android_env
image_dir "$image"
arms_ready "$arms"
[ "$snapshot" = 1 ] && stock_ready
android_port "$port"
bench_start android-boot
emu_ready

read -r -a arm_list <<<"$arms"
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# What ran the guest's CPU in each emu arm, for the note.
cpus=""
# One boot through android-bench.sh; records its numbers under PHASE.
bench_boot() {
  local arm=$1 avd=$2 phase=$3 kind=emu envs=() line state extra=() log
  shift 3
  log="bench-$BENCH_ROUND-$phase-${arm%%:*}-$$"
  case $arm in
    stock | stock-gpu) kind=$arm ;;
    emu:*) IFS=, read -r -a envs <<<"${arm#emu:}" ;;
    *) ;;
  esac
  [ "$phase" = warm ] && [ "$kind" != emu ] && extra=(-no-snapshot-load)
  line=$(env ${envs[@]+"${envs[@]}"} BENCH_EMU="$BENCH_EMU" PORT="$port" BENCH_BOOT="$([ "$phase" = cold ] && echo first || echo warm)" BENCH_GROUP="$image:$arm:$$" "$BENCH_REPO/scripts/android-bench.sh" \
    "$log" "$avd" "$kind" ${extra[@]+"${extra[@]}"} | tail -1)
  state=$(field state "$line")
  local a cpu
  a=$(arm_label "$arm")
  cpu=$(guest_cpu "$BENCH_REPO/bench/$log.log")
  if [ "$kind" = emu ] && [ -n "$cpu" ] && [[ $cpus != *" $a: $cpu."* ]]; then cpus+=" $a: $cpu."; fi
  [ "$state" != wrong-renderer ] || bench_die "$arm ran the wrong renderer (scripts/android-bench.sh says which above)"
  if [ "$state" != booted ]; then
    bench_sample "$a" "$phase: launch until sys.boot_completed, s" "${state:-failed}"
    return 1
  fi
  bench_renderer "$a" "$BENCH_REPO/bench/$log.log"
  bench_sample "$a" "$phase: launch until sys.boot_completed, s" "$(field boot_s "$line")"
  bench_sample "$a" "$phase: launch until adb lists the device, s" "$(field adb_s "$line")"
  bench_sample "$a" "$phase: peak RSS of the process tree, MB" "$(field peak_rss_mb "$line")"
  if [ "$phase" = warm ]; then
    bench_sample "$a" "warm: adb shell echo, s" "$(field echo "$line")"
    bench_sample "$a" "warm: guest 100k shell loop, s" "$(field loop100k "$line")"
    bench_sample "$a" "warm: guest 4x md5 of 64 MiB, s" "$(field md5x4 "$line")"
  fi
  [ "$(field load_starved "$line")" = yes ] && bench_log "round $BENCH_ROUND $arm $phase: load above the CPU count (load_starved=yes)"
  [ "$(field vcpu0_starved "$line")" = yes ] && bench_log "round $BENCH_ROUND $arm $phase: vCPU0 runs far below the other boots of this arm (vcpu0_starved=yes)"
  return 0
}

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  bench_round_start || break
  avd="bench-boot-$$-$BENCH_ROUND"
  avd_args=(-cores "$cores" -memory "$ram")
  [ -n "$lcd" ] && avd_args+=(-lcd "$lcd")
  for a in $(arm_avds "$avd" "$arms"); do avd_create "$a" "$IMAGE_DIR" "${avd_args[@]}"; done
  order=("${arm_list[@]}")
  if [ $((BENCH_ROUND % 2)) = 0 ]; then
    order=()
    for ((i = ${#arm_list[@]} - 1; i >= 0; i--)); do order+=("${arm_list[i]}"); done
  fi
  for arm in "${order[@]}"; do bench_boot "$arm" "$(arm_avd "$avd" "$arms" "$arm")" cold; done
  for arm in "${order[@]}"; do bench_boot "$arm" "$(arm_avd "$avd" "$arms" "$arm")" warm; done
  if [ "$snapshot" = 1 ]; then
    if SNAPSHOT_SAVE=1 android_boot stock "$avd" "$port" "$BENCH_WORK/snap-save.log"; then
      android_stop "$BOOT_PID" "$port"
      if android_boot stock "$avd" "$port" "$BENCH_WORK/snap-load.log"; then
        bench_sample "SDK emulator" "snapshot restore until sys.boot_completed, s" "$BOOT_S"
      fi
      android_stop "$BOOT_PID" "$port"
    fi
  fi
  for a in $(arm_avds "$avd" "$arms"); do avd_delete "$a"; done
  bench_round_end
done
bench_finish "$ARM_LABELS" "Image: $IMAGE_DIR (AVD created ${AVD_MODE:-fresh}), $cores vCPUs, $ram MB. Boots with -no-window -no-audio -no-boot-anim -no-snapshot-save (scripts/android-bench.sh); per-boot logs in bench/.$cpus"
