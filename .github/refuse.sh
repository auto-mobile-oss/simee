#!/usr/bin/env bash
# refuse.sh: the soak's WebView step on KVM, with one of ANGLE's binds refused, one after another.
set -uo pipefail
adb="$ANDROID_HOME/platform-tools/adb -s emulator-5554"
mkdir -p out
export EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu-system-x86_64 EMU_TIMEOUT_MULTIPLIER=10
./emu -avd race -port 5554 -cores 4 -no-audio -verbose -show-kernel > out/refuse.log 2>&1 &
emu=$!
for _ in $(seq 900); do
  grep -q 'emu: boot completed in' out/refuse.log && break
  kill -0 $emu 2> /dev/null || { echo "emu ended"; tail -5 out/refuse.log; exit 1; }
  sleep 1
done
grep -E "emu: guest CPU|emu: boot completed" out/refuse.log
sleep 30
$adb install -r soak.apk
$adb shell settings put global enable_gpu_debug_layers 1
$adb shell settings put global gpu_debug_app dev.simee.soak
$adb shell settings put global gpu_debug_layers VK_LAYER_SIMEE_refuse
try() {
  echo "== refuse $1"
  $adb shell setprop debug.simee.refuse "$1"
  $adb logcat -b all -c
  $adb shell am start -S -W -n dev.simee.soak/.Main --es do webview --ei id "$1" --ei limit 25 > /dev/null
  sleep 28
  $adb logcat -b all -d > "out/refuse-$1-$2.logcat"
  grep -aE "simee-refuse|simee-soak *:|gl_surface_egl|EGL_BAD|gl_context|gpu_init|Fatal signal|fault addr|BuildId.*monochrome|#0[0-9] pc|#1[0-9] pc" "out/refuse-$1-$2.logcat" |
    sed -E 's/^.{18} +//; s#/data/app/[^ ]*/##' | cut -c1-200 | head -45
}
try 0 a
for n in 1 2 3 4 5 6; do try $n a; done
try 0 b
for n in 1 2 3; do try $n b; done
kill -INT $emu
wait $emu
exit 0
