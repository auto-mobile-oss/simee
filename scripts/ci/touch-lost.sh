#!/usr/bin/env bash
# One-off, not for merging: what a watch and a TV draw under input, to choose the scenes of #5623.
#   touch-lost.sh API TAG ROUNDS
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 BENCH_EMU=$PWD/bin/fix/emu BENCH_SIMEE=$PWD/bin/fix/simee
. scripts/bench/lib.sh
bench_opt --no-quiet-gate
android_env
image_dir "system-images/android-$1/$2/x86_64"
port=5760 out=$PWD/out serial=emulator-5760
android_port "$port"
bench_start scenes
emu_ready
"$BENCH_ADB" start-server >/dev/null 2>&1
sh_() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" | tr -d '\r'; }
case $2 in *tv*) lcd=1920x1080@320 ;; *wear*) lcd=454x454@320 ;; *) lcd=720x1280@320 ;; esac
frames() { # every process that drew since the last reset
  sh_ dumpsys gfxinfo | awk '/^\*\* Graphics info for pid/ { p = $7 } /^Total frames rendered/ { if ($4 > 0) print p, $4 }' | xargs
}
shot() { with_timeout "$BENCH_SIMEE" screenshot "$avd" "$out/$1.png" >/dev/null 2>&1; }
reset() { for p in $(sh_ dumpsys gfxinfo | awk '/^\*\* Graphics info for pid/ { gsub(/\[|\]/, "", $7); print $7 }' | sort -u); do sh_ dumpsys gfxinfo "$p" reset >/dev/null; done; }
scene() { # NAME COMMAND...
  local n=$1 a t
  shift
  reset
  a=$(cpu_s "$BOOT_PID") t=$(cut -d' ' -f1 /proc/uptime)
  "$@"
  echo "SCENE $arm $n cores=$(awk -v a="$a" -v b="$(cpu_s "$BOOT_PID")" -v s="$t" -v e="$(cut -d' ' -f1 /proc/uptime)" 'BEGIN { printf "%.3f", (b - a) / (e - s) }') frames: $(frames)"
  shot "$arm-$n"
}
keys() { local i k; for i in 1 2 3 4 5; do for k in "$@"; do sh_ input keyevent "$k"; sleep 0.5; done; done; }
drag() { # X0 Y0 X1 Y1 in percent of the screen, there and back, 8 times
  local w=${lcd%%x*} h=${lcd#*x} i
  h=${h%@*}
  for i in 1 2 3 4 5 6 7 8; do
    sh_ input swipe $((w * $1 / 100)) $((h * $2 / 100)) $((w * $3 / 100)) $((h * $4 / 100)) 250; sleep 1
    sh_ input swipe $((w * $3 / 100)) $((h * $4 / 100)) $((w * $1 / 100)) $((h * $2 / 100)) 250; sleep 1
  done
}
for arm in stock sleep; do
  avd=scene-$arm
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd "$lcd"
  mode=emu; [ "$arm" = sleep ] || mode=emu:EMU_GUEST_WAITS=stock
  BOOT_TIMEOUT=300 android_boot "$mode" "$avd" "$port" "$out/$arm-emu.log" -accel on -gpu lavapipe || { echo "NOBOOT $arm"; "$BENCH_ADB" devices; tail -5 "$out/$arm-emu.log"; android_stop "$BOOT_PID" "$port"; continue; }
  echo "BOOT $arm $BOOT_S s; $(grep -c 'sleeps while it waits' "$out/$arm-emu.log") libraries sleep"
  sleep 60
  if [[ $2 = *wear* ]]; then
    # On its charger a watch shows only its charging screen, and off it it soon sleeps.
    sh_ settings put system screen_off_timeout 3600000
    sh_ settings put global stay_on_while_plugged_in 0
    for c in "power ac off" "power status discharging" "power capacity 90"; do "$BENCH_ADB" -s "$serial" emu $c; done
    sleep 3
    sh_ input keyevent WAKEUP; sleep 2; sh_ input keyevent HOME; sleep 2
    echo "POWER $arm $(sh_ dumpsys battery | grep -E 'powered|status|level' | xargs); $(sh_ dumpsys power | grep -m1 mWakefulness=)"
  fi
  sleep 25
  shot "$arm-home"
  echo "HOME $arm $(sh_ cmd package resolve-activity --brief -c android.intent.category.HOME -a android.intent.action.MAIN | tail -1); focus: $(sh_ dumpsys window | grep -m1 mCurrentFocus)"
  echo "SETTINGS $arm $(sh_ cmd package resolve-activity --brief -a android.settings.SETTINGS | tail -1)"
  scene idle sleep 30
  if [[ $2 = *tv* ]]; then scene home-keys keys DPAD_RIGHT DPAD_RIGHT DPAD_LEFT DPAD_LEFT DPAD_DOWN DPAD_UP
  else scene home-vertical drag 50 85 50 25; sh_ input keyevent HOME; sleep 2; scene home-horizontal drag 85 50 15 50; sh_ input keyevent WAKEUP; sh_ input keyevent HOME; sleep 2; fi
  sh_ am start -W -a android.settings.SETTINGS | grep -E "Status|Activity|TotalTime|Error" | xargs
  sleep 10
  shot "$arm-settings-open"
  if [[ $2 = *tv* ]]; then scene settings-keys keys DPAD_DOWN DPAD_DOWN DPAD_DOWN DPAD_UP DPAD_UP DPAD_UP
  else scene settings-drag drag 50 80 50 25; fi
  echo "FOCUS $arm $(sh_ dumpsys window | grep -m1 mCurrentFocus)"
  echo "CRASHES $arm $(sh_ logcat -d -b crash | grep -E '^.*Process: ' | sed 's/.*Process: //' | sort | uniq -c | xargs)"
  sh_ logcat -d -b crash | head -200 >"$out/$arm-crash.txt"
  android_stop "$BOOT_PID" "$port"
done
