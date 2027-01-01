#!/usr/bin/env bash
# needs: an arm64 SDK image provisioned, a built emu
# Boots one AVD's disks through a sequence of boots on simee's own arm64 CPU (EMU_ARM_CPU=interpreter, #6233), to say
# what a boot costs when the guest has less to do than in a first one (docs/research/arm64-speed/boot-work.md).
#
#   scripts/soft-arm-boot-seq.sh <emu> <translate> <cores> <seconds> <step>...
#
# Steps, each one boot to `boot completed` by scripts/soft-arm-android.sh (its log and phases in
# target/soft-arm-boot/<n>-<translate>-<step>/):
#   fresh       a new AVD, a pristine first boot (`-no-golden`)
#   fresh-lite  the same, made with `-profile software-lite` (540x960, 30 Hz)
#   again       the AVD of the step before, booted again: a second boot
#   clone       a new AVD cloned from the AVD of the step before (`-clone-avd`), which is what a golden gives a later AVD
# After a boot the guest settles for $SETTLE s (default 300) and powers itself off, so what comes next starts from a
# clean shutdown. A line for each boot goes to stdout and to results.txt; the exit status is that of the last failed boot.
set -euo pipefail
cd "$(dirname "$0")/.."

emu=${1:?usage: soft-arm-boot-seq.sh <emu> <translate> <cores> <seconds> <step>...}
translate=${2:?translate}
cores=${3:?cores}
limit=${4:?seconds}
shift 4
: "${ANDROID_HOME:?ANDROID_HOME names the SDK}"
settle=${SETTLE:-300}
n=0 status=0 prev='' avds=0
mkdir -p target/soft-arm-boot
for step in "$@"; do
  n=$((n + 1))
  case $step in
    fresh | fresh-lite)
      avds=$((avds + 1))
      avd=soft$avds
      lite=()
      [ "$step" = fresh-lite ] && lite=(-profile software-lite)
      "$emu" -provision 36 -tag default -abi arm64-v8a -create-avd "$avd" -no-golden "${lite[@]}"
      ;;
    again)
      [ -n "$prev" ] || {
        echo "soft-arm-boot-seq: again needs a boot before it" >&2
        exit 2
      }
      avd=$prev
      ;;
    clone)
      [ -n "$prev" ] || {
        echo "soft-arm-boot-seq: clone needs a boot before it" >&2
        exit 2
      }
      avds=$((avds + 1))
      avd=soft$avds
      "$emu" -clone-avd "$avd" -from "$prev"
      ;;
    *)
      echo "soft-arm-boot-seq: no step $step" >&2
      exit 2
      ;;
  esac
  boot=$PWD/target/soft-arm-boot/$n-$translate-$step
  ok=booted
  EMU_ARM_TRANSLATE=$translate SOFT_ARM_DIR=$boot SOFT_ARM_POWEROFF=1 SOFT_ARM_SETTLE=$settle \
    scripts/soft-arm-android.sh "$emu" "$avd" "$limit" -cores "$cores" | tee "$boot.out" || { ok=FAILED status=1; }
  ran=$(sed -n 's/^soft-arm-android: ran \([0-9]*\) s$/\1/p' "$boot.out")
  off=$(sed -n 's/^soft-arm-android: powered off after \([0-9]*\) s$/\1/p' "$boot.out")
  {
    echo "boot $n: $step on $avd, translate=$translate cores=$cores: $ok after $ran s, powered off ${off:-never} s after the settle of $settle s"
    sed -n '/^ *[0-9]* s  /p' "$boot.out"
  } | tee -a results.txt
  prev=$avd
done
exit "$status"
