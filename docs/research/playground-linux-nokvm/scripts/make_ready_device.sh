#!/usr/bin/env bash
# make_ready_device.sh <avd name> [non-debuggable apk] : a device folder that starts ready for the Playground on simee's own CPU.
# Starts from the image's golden user data (the first boot is already done), then, once, on this host:
#   - installs the non-debuggable Playground build (scripts/playground-non-debuggable.patch: `debuggable = False` in the app's BUILD.bazel;
#     a debuggable package is run by ART in a slow mode and is refused ahead-of-time compilation),
#   - gets past onboarding and login as a guest,
#   - compiles it ahead of time (`cmd package compile -m speed -f`),
#   - turns off the three animation scales (ANIMATIONS=0 to keep them),
#   - powers the guest off from inside (`reboot -p`), so everything is flushed, as the golden build does.
# Then `emu -clone-avd run1 -from <avd name>` gives a copy-on-write copy to start from. Boot options of the optimized arm: $EMU_OPTS (env.sh).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd); . "$here/env.sh"
avd=$1 apk=${2:-/workspaces/apk/playground-nodebug.apk}
rm -rf "$ANDROID_AVD_HOME/$avd.avd" "$ANDROID_AVD_HOME/$avd.ini"
"$EMU" -create-avd "$avd" -sysdir system-images/android-36/default/x86_64 ${CREATE_OPTS:-} >"$RES/make-$avd.create.log" 2>&1
"$here/boot_once.sh" "$avd" "make-$avd" ${EMU_OPTS:-} >/dev/null 2>&1
pid=$(cat "$RES/make-$avd.pid")
"$SIMEE" install "$avd" "$apk"
"$here/prep_app.sh" "$avd"
adbs shell dumpsys package "$PKG" | grep -E 'flags=\[' | head -1
s=$(now_ms); timeout 900 "$ADB" -s "$SERIAL" shell cmd package compile -m speed -f "$PKG"; echo "compile speed: $(( $(now_ms) - s )) ms"
adbs shell dumpsys package "$PKG" | grep 'status='
if [ "${ANIMATIONS:-0}" = 0 ]; then
  for k in window_animation_scale transition_animation_scale animator_duration_scale; do adbs shell settings put global $k 0; done
fi
"$SIMEE" call terminate "{\"device\":\"$avd\",\"bundle_id\":\"$PKG\"}" >/dev/null 2>&1 || true
sleep 20
adbs shell reboot -p || true
for _ in $(seq 120); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done
kill -0 "$pid" 2>/dev/null && { echo "emu still running; stopping"; "$here/stop.sh" "make-$avd"; }
du -sh "$ANDROID_AVD_HOME/$avd.avd"
