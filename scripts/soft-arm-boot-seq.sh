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
#   golden      a new AVD made as `-create-avd` makes it: the image's golden user data is built first (a boot, a reboot, both
#               settled, a power off) and the AVD starts from it; the build's time is in the line of the boot
#   golden-clone  another AVD made by `-create-avd`, which clones the golden the step before built
#   clone       a new AVD cloned from the AVD of the step before (`-clone-avd`), which is what a golden gives a later AVD
# `STEP@trim+trim` boots with EMU_ARM_TRIMS=default,trim,trim (`STEP@-` with the default ones alone), to compare trims on the
# same disks on one runner. After a first boot (fresh*) the guest settles for $SETTLE s (default 300), after another for 30 s, and
# powers itself off (`adb` needed), so what comes next starts from a clean shutdown. A line for each boot goes to stdout and to results.txt; the exit status is that of the last failed boot.
set -euo pipefail
cd "$(dirname "$0")/.."

emu=${1:?usage: soft-arm-boot-seq.sh <emu> <translate> <cores> <seconds> <step>...}
translate=${2:?translate}
cores=${3:?cores}
limit=${4:?seconds}
shift 4
: "${ANDROID_HOME:?ANDROID_HOME names the SDK}"
n=0 status=0 prev="" avds=0 create_s=
mkdir -p target/soft-arm-boot
for given in "$@"; do
  n=$((n + 1))
  step=${given%%@*}
  trims=${EMU_ARM_TRIMS:-default}
  if [[ $given == *@* ]]; then
    trims=default,${given#*@}
    trims=${trims//+/,}
    [ "${given#*@}" = - ] && trims=default
  fi
  # `console-quiet` in the trims: no -show-kernel for this boot.
  show_kernel=${SOFT_ARM_SHOW_KERNEL:-1}
  if [[ $trims == *console-quiet* ]]; then
    show_kernel=0
    trims=${trims//console-quiet/}
    trims=${trims//,,/,}
    trims=${trims%,}
  fi
  settle=30
  [[ $step == fresh* ]] && settle=${SETTLE:-300}
  case $step in
    fresh | fresh-lite)
      avds=$((avds + 1))
      avd=soft$avds
      lite=()
      [ "$step" = fresh-lite ] && lite=(-profile software-lite)
      "$emu" -provision 36 -tag default -abi arm64-v8a -create-avd "$avd" -no-golden "${lite[@]}"
      ;;
    golden | golden-clone)
      avds=$((avds + 1))
      avd=soft$avds
      made=$SECONDS
      EMU_ARM_CPU=interpreter EMU_ARM_TRANSLATE=$translate "$emu" -provision 36 -tag default -abi arm64-v8a -create-avd "$avd" -cores "$cores" |
        tee "target/soft-arm-boot/$n-create.txt"
      create_s=$((SECONDS - made))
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
  boot=$PWD/target/soft-arm-boot/$n-$translate-${given//[^A-Za-z0-9-]/_}
  ok=booted
  SOFT_ARM_SHOW_KERNEL=$show_kernel SOFT_ARM_PS=1 EMU_ARM_TRIMS=$trims EMU_ARM_TRANSLATE=$translate SOFT_ARM_DIR=$boot SOFT_ARM_POWEROFF=1 SOFT_ARM_SETTLE=$settle \
    scripts/soft-arm-android.sh "$emu" "$avd" "$limit" -cores "$cores" | tee "$boot.out" || { ok=FAILED status=1; }
  ran=$(sed -n 's/^soft-arm-android: ran \([0-9]*\) s$/\1/p' "$boot.out")
  off=$(sed -n 's/^soft-arm-android: powered off after \([0-9]*\) s$/\1/p' "$boot.out")
  {
    [ -n "${create_s:-}" ] && echo "-create-avd of $avd took $create_s s: $(grep -a '^golden:' "target/soft-arm-boot/$n-create.txt" | tail -2 | tr '\n' ' ')"
    echo "boot $n: $given on $avd, trims $trims, translate=$translate cores=$cores: $ok after $ran s, powered off ${off:-never} s after the settle of $settle s"
    sed -n '/^ *[0-9]* s  /p' "$boot.out"
  } | tee -a results.txt
  create_s=
  prev=$avd
done
exit "$status"
