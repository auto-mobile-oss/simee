#!/usr/bin/env bash
# One-off, not for merging: which UWB port an image wants (#5676).
#   touch-lost.sh API TAG ROUNDS
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 BENCH_EMU=$PWD/bin/fix/emu BENCH_SIMEE=$PWD/bin/fix/simee
. scripts/bench/lib.sh
bench_opt --no-quiet-gate
android_env
image_dir "system-images/android-$1/$2/x86_64"
port=5760 out=$PWD/out serial=emulator-5760 avd=uwb
android_port "$port"
bench_start uwb
emu_ready
"$BENCH_ADB" start-server >/dev/null 2>&1
sh_() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" 2>&1 | tr -d '\r'; }
echo "HOST files: $(ls "$ANDROID_HOME/system-images/android-$1/$2/x86_64" | xargs)"
grep -rn -i uwb "$ANDROID_HOME/system-images/android-$1/$2/x86_64" --include='*.prop' --include='*.ini' --include='*.json' | sed 's/^/HOST /'
for arm in main fix; do
  BENCH_EMU=$PWD/bin/$arm/emu avd=uwb-$arm
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 454x454@320
  for b in 1 2; do
    if BOOT_TIMEOUT=300 android_boot emu "$avd" "$port" "$out/$arm-$b-emu.log" -accel on -gpu lavapipe; then r=${BOOT_S}s; else r=NOBOOT; fi
    sleep 45
    echo "RESULT $arm boot=$b $r crashes=$(sh_ logcat -d -b crash | grep -c 'Fatal signal') uwb_dev=$(sh_ readlink /dev/uwb0) state=$(sh_ getprop init.svc.vendor.uwb_hal) hal=$(sh_ 'dumpsys -l 2>/dev/null | grep -ic uwb') bt=$(sh_ settings get global bluetooth_on) crashed: $(sh_ logcat -d -b crash | grep 'Cmdline: ' | sed 's/.*Cmdline: //' | sort | uniq -c | xargs)"
    sh_ logcat -d -b all | grep -i uwb >"$out/$arm-$b-uwb.txt"
    android_stop "$BOOT_PID" "$port"
  done
done
