#!/usr/bin/env bash
# The #3878 renderer check on a booted Android device: a guest process that exits holding Vulkan
# memory dedicated to images it never bound (dedicated-exit.c), and an app launch and
# `am force-stop`, round after round, with the emulator's PID checked after each. A renderer that
# frees a dead process's memory after its images dies on the first round on MoltenVK; one that
# frees memory first survives every round.
#
#   scripts/gfxstream/dedicated-exit.sh <serial> <emulator pid> [rounds] [bind]
#
# rounds defaults to 50. `bind` binds the memory first: the control, which any renderer survives.
# Builds the program with the newest NDK under $ANDROID_HOME/ndk (ANDROID_NDK_ROOT wins) and
# pushes it to /data/local/tmp. Prints one line per round; exits 1 when the emulator is gone, 2 when the program fails to run.
set -uo pipefail
usage="usage: scripts/gfxstream/dedicated-exit.sh <serial> <emulator pid> [rounds] [bind]"
serial=${1:?$usage}
pid=${2:?$usage}
rounds=${3:-50}
mode=${4:-}
kill -0 "$pid" 2>/dev/null || {
  echo "dedicated-exit: no process $pid" >&2
  exit 2
}
here=$(cd "$(dirname "$0")" && pwd)
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
adb() { "$sdk/platform-tools/adb" -s "$serial" "$@"; }

ndk=${ANDROID_NDK_ROOT:-$(find "$sdk/ndk" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -1)}
cc=$(find "$ndk/toolchains/llvm/prebuilt" -maxdepth 3 -name 'aarch64-linux-android34-clang' | head -1)
[[ -x $cc ]] || {
  echo "dedicated-exit: no NDK clang for aarch64-linux-android34 under ${ndk:-$sdk/ndk}" >&2
  exit 2
}
out=$(mktemp -d)
trap 'rm -r "$out"' EXIT
"$cc" "$here/dedicated-exit.c" -lvulkan -o "$out/dedicated-exit" || exit 2
adb push "$out/dedicated-exit" /data/local/tmp/simee-dedicated-exit >/dev/null || exit 2
adb shell sync

alive() {
  kill -0 "$pid" 2>/dev/null && return 0
  echo "round $1: emulator $pid gone after $2"
  exit 1
}
for ((r = 1; r <= rounds; r++)); do
  adb shell /data/local/tmp/simee-dedicated-exit "$mode" >/dev/null || {
    sleep 1
    alive "$r" "a process exited with unbound dedicated memory"
    echo "round $r: dedicated-exit failed to run on the device (no Vulkan, wrong ABI or a failed allocation)" >&2
    exit 2
  }
  sleep 1
  alive "$r" "a process exited with unbound dedicated memory"
  adb shell am start -W -n com.android.settings/.Settings >/dev/null
  adb shell am force-stop com.android.settings
  sleep 1
  alive "$r" "am force-stop com.android.settings"
  echo "round $r ok"
done
echo "dedicated-exit: $rounds rounds, emulator $pid alive"
