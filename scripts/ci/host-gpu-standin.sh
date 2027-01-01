#!/usr/bin/env bash
# needs: an AVD, the renderer (emu -provision-renderer) and a Vulkan loader with a software driver (mesa-vulkan-drivers)
# `-gpu host` with Mesa's lavapipe standing in for the host's GPU driver (#4032, #2239): a hosted runner has no GPU, so the
# driver is the loader's own llvmpipe, which the probe accepts only with EMU_HOST_GPU_ALLOW_SOFTWARE=1. Everything else
# is the path a GPU takes: no driver of the renderer's is named, the loader finds it, the renderer asks it for opaque
# file descriptors alone (no shared memory of the renderer's), and emu maps each blob through the descriptor the driver
# exports. The boot has to reach the launcher, drawn, and a swipe has to change it (where there is an adb).
#
#   scripts/ci/host-gpu-standin.sh <emu> <adb> <avd> <output dir> [boot seconds]
#
# HOST_GPU_PROBE_ONLY=1 stops after the probe (no boot). On arm64 Linux without KVM set EMU_ARM_CPU=interpreter and EMU_ARM_TRANSLATE=1 and a long time (hours); on x86_64
# with KVM, `EMU_X86_BOARD=native` and about 3 minutes. Proves the path works, not that it is fast: a software
# driver on a shared runner is nothing to publish (docs/research/arm64-speed/host-gpu.md).
set -euo pipefail
emu=${1:?emu} adb_bin=${2:?adb} avd=${3:?avd} out=${4:?output dir}
limit=${5:-600}
# HOST_GPU_MODE=lavapipe boots the same AVD on the default driver instead, for the time to compare: nothing of the host path is checked.
mode=${HOST_GPU_MODE:-host}
here=$(dirname "$0")
mkdir -p "$out"
port=5554
adb() { timeout 60 "$adb_bin" -s "emulator-$port" "$@"; }
fail() {
  echo "::error::$1"
  exit 1
}
pid=
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT

# The renderer's Vulkan loader finds only what the host has; say what that is.
vulkaninfo --summary 2>/dev/null | grep -E 'deviceName|deviceType' | tee "$out/loader.txt" || true
grep -q 'llvmpipe' "$out/loader.txt" || fail "the loader has no llvmpipe to stand in (apt-get install mesa-vulkan-drivers)"

export EMU_HOST_GPU_ALLOW_SOFTWARE=1
if [ "$mode" = host ]; then
  # Without the opt-in the probe refuses a software device, and the boot runs the default driver with the reason.
  log=$out/refused.log
  EMU_HOST_GPU_ALLOW_SOFTWARE=0 "$emu" -avd "$avd" -gpu host -dry-run >"$log" 2>&1 || fail "-dry-run failed: $(tail -3 "$log")"
  grep '^vulkan ' "$log" | tee -a "$out/summary.txt"
  grep -qiE 'vulkan.*(lavapipe|swiftshader) \(-gpu host: .*draws on the CPU' "$log" || fail "-gpu host took a software driver for a GPU: $(grep -i vulkan "$log")"

  # The boot the plan announces, asked of the probe alone: a minute, for a host whose boot takes hours.
  "$emu" -avd "$avd" -gpu host -dry-run 2>&1 | tee "$out/accepted.log" | grep '^vulkan ' | tee -a "$out/summary.txt"
  grep -qiE 'vulkan +host \(rendering on llvmpipe.*memory shared as OpaqueFd\)' "$out/accepted.log" || fail "the probe didn't draw on llvmpipe with opaque descriptors"
  [ -z "${HOST_GPU_PROBE_ONLY:-}" ] || exit 0
fi
log=$out/boot-$mode.log
start=$SECONDS
"$emu" -avd "$avd" -gpu "$mode" -port "$port" -profile full -no-audio -no-snapshot -verbose -logcat-output "$log.logcat" >"$log" 2>&1 &
pid=$!
# Google ships no arm64 Linux adb: without one the console takes the screenshot and the swipe is left out.
if [ -x "$adb_bin" ]; then "$adb_bin" start-server >/dev/null; else adb_bin=; fi
while ! grep -aq '^emu: boot completed in' "$log"; do
  kill -0 "$pid" 2>/dev/null || fail "emu exited before the boot completed: $(tail -5 "$log")"
  [ $((SECONDS - start)) -lt "$limit" ] || fail "no boot completed in $limit s"
  sleep 5
done
echo "boot completed after $((SECONDS - start)) s"

# The driver the boot drew on, and how its memory reached the guest.
echo "$mode: boot completed after $((SECONDS - start)) s" >>"$out/summary.txt"
grep -aE '^emu: (-gpu host|rendering on|gpu:)' "$log" | tee -a "$out/summary.txt"
if [ "$mode" = host ]; then
  grep -aq '^emu: -gpu host: rendering on llvmpipe' "$log" || fail "the probe didn't draw on the loader's llvmpipe"
  grep -aq 'memory shared as OpaqueFd' "$log" || fail "the memory wasn't shared as opaque descriptors"
  if grep -aE "^emu: gpu: .*can't map|^emu: -gpu host: .*running" "$log"; then fail "a blob couldn't be mapped, or the GPU was given up"; fi
fi

# The launcher is drawn (the boot animation is under 30 KB, the wallpaper alone over 600), and a swipe changes it.
# console <command>: one command on emu's console, with its token.
console() {
  local token
  token=$(cat "$HOME/.emulator_console_auth_token")
  exec 3<>"/dev/tcp/127.0.0.1/$port"
  printf 'auth %s\r\n%s\r\nquit\r\n' "$token" "$1" >&3
  timeout 30 cat <&3 || true
  exec 3>&-
}
screen() {
  if [ -n "$adb_bin" ]; then adb exec-out screencap -p >"$1" 2>/dev/null; else console "screenshot $(realpath "$1")" >/dev/null; fi
}
shot() {
  local until=$((SECONDS + ${HOST_GPU_SHOT_SECONDS:-120}))
  while [ "$SECONDS" -lt "$until" ]; do
    if screen "$1" && python3 -I "$here/png-drawn.py" "$@"; then return; fi
    sleep 2
  done
  fail "the screen never showed what $1 should"
}
sleep 20
shot "$out/launcher-$mode.png" 200000
if [ -n "$adb_bin" ]; then
  adb shell 'input swipe 360 1100 360 300 300; sleep 2'
  shot "$out/drawer-$mode.png" 50000
  if cmp -s "$out/launcher-$mode.png" "$out/drawer-$mode.png"; then fail "a swipe up changed nothing on the screen"; fi
fi

kill -INT "$pid"
wait "$pid" || true
pid=
if [ -f "$log.logcat" ] && grep -aE 'F DEBUG.*(surfaceflinger|composer|allocator|system_server|systemui)' "$log.logcat"; then fail "a service that draws crashed"; fi
echo "-gpu $mode drew the launcher in $((SECONDS - start)) s (the driver is the loader's llvmpipe for host)" | tee -a "$out/summary.txt"
