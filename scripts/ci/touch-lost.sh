#!/usr/bin/env bash
# One-off, not for merging: the camera on each Vulkan driver (#4160).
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
lib=$(dirname "$(find "$ANDROID_HOME" -path '*renderer-fork*' -name vk_swiftshader_icd.json | head -1)")
[ -f "$lib/vk_swiftshader_icd.json" ] || lib=$(dirname "$(find "$ANDROID_HOME" -name vk_swiftshader_icd.json | head -1)")
emu_not_simees_renderer() { return 1; }
echo "HOST swiftshader manifest in $lib; udmabuf: $(ls -l /dev/udmabuf 2>&1)"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
# Taps the first-run buttons (permissions, locations) of the camera app, up to 5 of them.
dismiss() {
  local xy
  for _ in 1 2 3 4 5; do
    sh_ uiautomator dump /sdcard/ui.xml >/dev/null
    xy=$(sh_ cat /sdcard/ui.xml | python3 -c '
import re,sys
for t in re.findall(r"<node [^>]*>", sys.stdin.read()):
    a=dict(re.findall(r"([\w-]+)=\"([^\"]*)\"", t))
    if re.fullmatch(r"(?i)next|ok|got it|skip|no thanks|allow|while using the app|continue", a.get("text","")):
        x0,y0,x1,y1=map(int,re.findall(r"\d+",a["bounds"])); print((x0+x1)//2,(y0+y1)//2); break')
    [ -n "$xy" ] || return 0
    # shellcheck disable=SC2086
    sh_ input tap $xy
    sleep 2
  done
}
shot() { with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$out/$1.png"; }
media() { sh_ 'find /sdcard/DCIM /sdcard/Pictures /sdcard/Movies -type f -size +0 2>/dev/null' | grep -ciE "\.$1$"; }
# NAME FLAGS: the default camera app on the test card: preview, a photo, 6 s of video.
camera() {
  local name=$1 pkg cams rc=running log jpg mp4 f
  shift
  log=$out/$name.log BENCH_EMU=$PWD/bin/fix/emu
  avd=cam-$name
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  if ! BOOT_TIMEOUT=240 android_boot emu "$avd" "$port" "$log" -camera-back pattern:testcard "$@"; then
    echo "RESULT $name NOBOOT"
    tail -5 "$log"
    return
  fi
  sleep 20
  cams=$(sh_ dumpsys media.camera | sed -n 's/^Number of camera devices: //p' | head -1)
  pkg=$(sh_ cmd package resolve-activity --brief -a android.media.action.STILL_IMAGE_CAMERA | tail -1)
  for p in CAMERA RECORD_AUDIO ACCESS_FINE_LOCATION ACCESS_COARSE_LOCATION READ_EXTERNAL_STORAGE WRITE_EXTERNAL_STORAGE; do sh_ pm grant "${pkg%%/*}" android.permission.$p >/dev/null; done
  sh_ am start -W -a android.media.action.STILL_IMAGE_CAMERA >/dev/null
  sleep 6
  dismiss
  sleep 4
  shot "$name-preview"
  sh_ input keyevent KEYCODE_CAMERA
  sleep 5
  jpg=$(media jpg)
  sh_ am start -W -a android.media.action.VIDEO_CAMERA >/dev/null
  sleep 5
  dismiss
  shot "$name-video"
  sh_ input keyevent KEYCODE_CAMERA
  sleep 6
  shot "$name-recording"
  sh_ input keyevent KEYCODE_CAMERA
  sleep 5
  mp4=$(media mp4)
  for f in $(sh_ 'find /sdcard/DCIM /sdcard/Pictures /sdcard/Movies -type f -size +0' | grep -iE '\.(jpg|mp4)$'); do with_timeout "$BENCH_ADB" -s "$serial" pull "$f" "$out/$name-$(basename "$f")" >/dev/null 2>&1; done
  sh_ logcat -d -b crash >"$out/$name-crash.txt"
  sh_ logcat -d >"$out/$name-logcat.txt"
  sh_ dumpsys media.camera >"$out/$name-camera.txt"
  kill -0 "$BOOT_PID" 2>/dev/null || { wait "$BOOT_PID"; rc=exited_$?; }
  echo "RESULT $name ${BOOT_S}s cameras=${cams:-?} app=$pkg photos=$jpg videos=$mp4 crashes=$(grep -cE 'FATAL EXCEPTION|Fatal signal' "$out/$name-crash.txt") emu=$rc | $(grep -aE '^emu: rendering on' "$log" | xargs)"
  grep -aE '^emu: .*camera' "$log" | sort -u | head -5 | sed 's/^/    /'
  [ "$rc" != running ] || android_stop "$BOOT_PID" "$port"
}
camera swiftshader -gpu swiftshader
camera lavapipe -gpu lavapipe
