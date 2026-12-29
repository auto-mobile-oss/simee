#!/usr/bin/env bash
# run_arm.sh <baseline|optimized> <run#> [ready-avd]
# One complete cycle of an arm, on a fresh AVD, with times from emu's start:
#   baseline:  `emu -create-avd` (a clone of the image's golden user data) + boot + `simee install` of the debug APK (as the repository's
#              `bazel build --config=android //ondevice/android/playground/app` makes it) + launch + onboarding as a guest;
#              the first screen is the onboarding's ("Skip").
#   optimized: a clone of the ready device that make_ready_device.sh made (the app installed, non-debuggable, compiled `speed`,
#              past onboarding) + boot + launch; the first screen is Home ("Discover" in the bottom bar).
# Then measure_app.py (every per-app measure), then emu's final RSS and counters. Writes $RES/<arm>-<run>.*.json and removes the AVD.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd); . "$here/env.sh"
arm=$1 n=$2 ready=${3:-ready}
label=$arm-$n avd=$arm$n
rm -rf "$ANDROID_AVD_HOME/$avd.avd" "$ANDROID_AVD_HOME/$avd.ini"
read -r u0 i0 s0 t0 < <(cpu_snap)
if [ "$arm" = baseline ]; then
  "$EMU" -create-avd "$avd" -sysdir system-images/android-36/default/x86_64 >"$RES/$label.create.log" 2>&1
else
  "$EMU" -clone-avd "$avd" -from "$ready" >"$RES/$label.create.log" 2>&1
fi
opts=${EMU_OPTS:-}
"$here/boot_once.sh" "$avd" "$label" $opts >/dev/null 2>&1
pid=$(cat "$RES/$label.pid")
boot_ms=$(python3 -I -c "import json;print(json.load(open('$RES/$label.boot.json'))['boot_completed_ms'])")
launcher_ms=$(python3 -I -c "import json;print(json.load(open('$RES/$label.boot.json'))['launcher_ms'])")
# From the moment the boot script started (emu's start) to the app's first screen. boot_once.sh's clock is its own start, so keep a stamp.
t_boot_start=$(( $(now_ms) - launcher_ms ))   # approximate: launcher seen at launcher_ms
if [ "$arm" = baseline ]; then
  "$SIMEE" install "$avd" "$APK" >/dev/null 2>&1; t_install=$(now_ms)
  "$SIMEE" launch "$avd" "$PKG" --wait-foreground >/dev/null 2>&1
  want='"Skip"'
else
  "$SIMEE" launch "$avd" "$PKG" --wait-foreground >/dev/null 2>&1
  want='"Discover"'
fi
until "$SIMEE" observe "$avd" 2>/dev/null | grep -q "$want"; do sleep 0.5; [ $(( $(now_ms) - t_boot_start )) -lt 900000 ] || break; done
first_screen_ms=$(( $(now_ms) - t_boot_start ))
[ "$arm" = baseline ] && "$here/prep_app.sh" "$avd" >/dev/null 2>&1
read -r u1 i1 s1 t1 < <(cpu_snap)
python3 -I - "$RES/$label.first.json" "$boot_ms" "$launcher_ms" "$first_screen_ms" "$want" <<'PY'
import json,sys; f,b,l,s,w=sys.argv[1:]
json.dump({"boot_completed_ms":int(b),"launcher_ms":int(l),"first_screen_ms":int(s),"first_screen_text":w},open(f,"w"))
PY
python3 -I "$here/measure_app.py" "$label" "$avd" "$RES/$label.app.json" >"$RES/$label.measure.out" 2>&1
"$here/stop.sh" "$label"; sleep 3
rm -rf "$ANDROID_AVD_HOME/$avd.avd" "$ANDROID_AVD_HOME/$avd.ini"
echo "$label done: boot ${boot_ms} launcher ${launcher_ms} first screen ${first_screen_ms}"
