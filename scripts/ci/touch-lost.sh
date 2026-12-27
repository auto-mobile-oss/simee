#!/usr/bin/env bash
# One-off, not for merging: does adb work on a device whose first boot is on a host without an adb key (#5662)?
#   touch-lost.sh API TAG ROUNDS
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 BENCH_EMU=$PWD/bin/fix/emu BENCH_SIMEE=$PWD/bin/fix/simee
. scripts/bench/lib.sh
bench_opt --no-quiet-gate
android_env
image_dir "system-images/android-$1/$2/x86_64"
port=5760 out=$PWD/out
android_port "$port"
bench_start adb-key
emu_ready
serial=emulator-$port
try() { # ROUND ARM: a new device on a host without a key, booted twice
  local r=$1 arm=$2 avd=key-$2-$1 b res state
  BENCH_EMU=$PWD/bin/$arm/emu
  "$BENCH_ADB" kill-server >/dev/null 2>&1
  export HOME=$RUNNER_TEMP/home-$arm-$r
  mkdir -p "$HOME"
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  "$BENCH_EMU" -avd "$avd" -dry-run >/dev/null 2>&1
  echo "KEYS $r $arm after a dry run: $(find "$HOME" -name 'adbkey*' | wc -l)"
  for b in 1 2; do
    res=works
    BOOT_TIMEOUT=100 android_boot emu "$avd" "$port" "$out/$r-$arm-$b-emu.log" -accel on -gpu lavapipe || res=no-adb
    state=$("$BENCH_ADB" devices | awk -v s="$serial" '$1 == s { print $2 }')
    echo "RESULT $r $arm boot=$b $res state=$state boot_s=${BOOT_S:-none} $(grep -o 'boot completed in .*' "$out/$r-$arm-$b-emu.log" | tr ' ' _) wrote=$(grep -c "which the host didn't have" "$out/$r-$arm-$b-emu.log")"
    android_stop "$BOOT_PID" "$port"
  done
}
for r in $(seq 1 "$3"); do
  if [ $((r % 2)) = 1 ]; then try "$r" main; try "$r" fix; else try "$r" fix; try "$r" main; fi
done
