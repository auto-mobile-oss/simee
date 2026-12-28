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
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 454x454@320
BOOT_TIMEOUT=300 android_boot emu "$avd" "$port" "$out/emu.log" -accel on -gpu lavapipe || echo NOBOOT
sleep 20
sh_ 'getprop | grep -i uwb; grep -n -i uwb /vendor/build.prop; grep -rn -i uwb /vendor/etc/init /vendor/etc/ueventd.rc; ls -lZ /dev/uwb0 /dev/hvc* /dev/vport*; for p in /sys/class/virtio-ports/*; do echo "$p $(cat $p/name)"; done; ls -l /vendor/bin/hw | grep -i uwb; pidof android.hardware.uwb-service' | sed 's/^/GUEST /'
sh_ logcat -d -b all | grep -i uwb | grep -v DEBUG | head -40 | sed 's/^/LOG /'
echo "CRASHES $(sh_ logcat -d -b crash | grep -c 'Fatal signal')"
android_stop "$BOOT_PID" "$port"
