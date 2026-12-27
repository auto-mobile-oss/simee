#!/usr/bin/env bash
# One-off, not for merging: how often emu's touchscreen moves nothing after a boot, and what the guest says then.
#   touch-lost.sh API TAG
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 BENCH_EMU=$PWD/bin/emu BENCH_SIMEE=$PWD/bin/simee
. scripts/bench/lib.sh
bench_opt --no-quiet-gate
android_env
image_dir "system-images/android-$1/$2/x86_64"
port=5760 avd=touch-lost out=$PWD/out app=com.android.settings
android_port "$port"
bench_start touch-lost
emu_ready
simee_ready
serial=emulator-$port
sh_() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" 2>&1 | tr -d '\r'; }
frames() { sh_ dumpsys gfxinfo $app | sed -n 's/^Total frames rendered: //p' | head -1; }
host_swipes() {
  for _ in 1 2 3; do
    with_timeout "$BENCH_SIMEE" swipe "$avd" 360 1000 360 300 || echo "swipe failed"
    sleep 1
    with_timeout "$BENCH_SIMEE" swipe "$avd" 360 300 360 1000 || echo "swipe failed"
    sleep 1
  done
}
# try LABEL COMMAND...: the frames Settings draws for that command.
try() {
  local l=$1
  shift
  sh_ dumpsys gfxinfo $app reset >/dev/null
  "$@" >>"$out/$b-try.txt" 2>&1
  echo "boot $b $l: $(frames) frames"
}
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
for b in 0 1 2 3 4 5 6 7 8; do
  BOOT_TIMEOUT=600 android_boot emu "$avd" "$port" "$out/$b-emu.log" -accel on -gpu lavapipe || { echo "boot $b: none"; android_stop "$BOOT_PID" "$port"; continue; }
  sleep 30
  sh_ am force-stop $app >/dev/null
  sh_ am start -W -n $app/.Settings >/dev/null
  sleep 8
  "$BENCH_ADB" -s "$serial" shell "timeout 25 getevent -lt" >"$out/$b-getevent.txt" 2>&1 &
  g=$!
  sleep 1
  try "host swipes" host_swipes
  sh_ dumpsys input >"$out/$b-input.txt"
  sh_ dumpsys window windows >"$out/$b-windows.txt"
  sh_ dumpsys display >"$out/$b-display.txt"
  sh_ getevent -lp >"$out/$b-devices.txt"
  sh_ 'su root dmesg | grep -iE "input|virtio"' >"$out/$b-dmesg.txt"
  sh_ logcat -d -b all -v threadtime | gzip >"$out/$b-logcat.txt.gz"
  wait "$g"
  echo "boot $b getevent lines: $(grep -c 'ABS_MT_POSITION' "$out/$b-getevent.txt")"
  try "input swipe" sh_ input swipe 360 1000 360 300 250
  try "host swipes again" host_swipes
  sh_ input keyevent KEYCODE_SLEEP; sleep 2; sh_ input keyevent KEYCODE_WAKEUP; sleep 2; sh_ wm dismiss-keyguard; sleep 2
  try "host swipes after the screen was off" host_swipes
  sh_ dumpsys input >"$out/$b-input-after.txt"
  android_stop "$BOOT_PID" "$port"
done
