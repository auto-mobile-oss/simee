#!/usr/bin/env bash
# One-off, not for merging: does Android have emu's touchscreen after a boot, with main's emu and with the fix (#5643)?
#   touch-lost.sh API TAG ROUNDS
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 BENCH_EMU=$PWD/bin/fix/emu BENCH_SIMEE=$PWD/bin/fix/simee
. scripts/bench/lib.sh
bench_opt --no-quiet-gate
android_env
image_dir "system-images/android-$1/$2/x86_64"
port=5760 out=$PWD/out app=com.android.settings
android_port "$port"
bench_start touch-lost
emu_ready
simee_ready
serial=emulator-$port
sh_() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" 2>&1 | tr -d '\r'; }
boot() { # ROUND ARM
  local r=$1 arm=$2 avd=touch-$2 l="$out/$1-$2" has frames early crash
  BENCH_EMU=$PWD/bin/$arm/emu
  if ! BOOT_TIMEOUT=240 android_boot emu "$avd" "$port" "$l-emu.log" -accel on -gpu lavapipe; then
    echo "RESULT $r $arm noboot"
    "$BENCH_ADB" devices -l; ls -l ~/.android; grep "boot completed in" "$l-emu.log"
    android_stop "$BOOT_PID" "$port"
    return
  fi
  sleep 10
  sh_ am force-stop $app >/dev/null
  sh_ am start -W -n $app/.Settings >/dev/null
  sleep 6
  sh_ dumpsys gfxinfo $app reset >/dev/null
  for _ in 1 2; do
    with_timeout "$BENCH_SIMEE" swipe "$avd" 360 1000 360 300 >/dev/null || echo "swipe failed"
    sleep 1
    with_timeout "$BENCH_SIMEE" swipe "$avd" 360 300 360 1000 >/dev/null || echo "swipe failed"
    sleep 1
  done
  frames=$(sh_ dumpsys gfxinfo $app | sed -n 's/^Total frames rendered: //p' | head -1)
  sh_ dumpsys input >"$l-input.txt"
  sh_ logcat -d -b all -v threadtime >"$l-logcat.txt"
  has=$(sed '/^Input Reader State/q' "$l-input.txt" | grep -c ': virtio_input_multi_touch_1$')
  early=$(grep -c 'init *: Loaded* *.*virtio_input.ko\|init *: Loading module /lib/modules/virtio_input.ko' "$l-logcat.txt")
  crash=$(grep -c 'FATAL EXCEPTION\|Fatal signal' "$l-logcat.txt")
  echo "RESULT $r $arm touchscreen=$has frames=$frames first_stage=$early boot_s=$BOOT_S crashes=$crash"
  with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$l.png"
  gzip -f "$l-logcat.txt"
  android_stop "$BOOT_PID" "$port"
}
for arm in fix main; do avd_create "touch-$arm" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320; done
for r in $(seq 0 "$3"); do
  if [ $((r % 2)) = 1 ]; then boot "$r" main; boot "$r" fix; else boot "$r" fix; boot "$r" main; fi
done
