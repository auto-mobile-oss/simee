#!/usr/bin/env bash
# needs: a booted arm64 guest on adb, adb
# What app windows draw with, and how fast, on the emulator path (guest Vulkan or GLES through gfxstream to the host's
# lavapipe), after `boot completed`: the guest's rendering pipeline, and the frame times the framework measures for
# scrolls in Settings and on the launcher. A lighter run than scripts/soft-arm-apps.sh, for comparing host drivers on one
# runner (docs/research/arm64-speed/lavapipe.md); scripts/soft-arm-android.sh runs it with SOFT_ARM_APPS_SCRIPT.
# Meant for a throwaway guest: it restarts adbd as root and changes settings.
#
#   scripts/soft-arm-frames.sh <serial> <unused> <out-dir>
#
# Writes <out-dir>/apps.txt, one `key value...` a line, as soft-arm-apps.sh does: `MS`, `FAIL`, `GUEST` (what the guest
# says about its rendering), `GFX <app> ...` (the framework's frame statistics of a scroll).
set -uo pipefail

serial=${1:?usage: soft-arm-frames.sh <serial> <unused> <out-dir>}
out=${3:?usage: soft-arm-frames.sh <serial> <unused> <out-dir>}
adb=${ADB:-adb}
mkdir -p "$out"
result=$out/apps.txt
: >"$result"
start=$SECONDS

say() { echo "$*" | tee -a "$result"; }
sh_() {
  local t=$1
  shift
  timeout "$t" "$adb" -s "$serial" shell "$@" </dev/null | tr -d '\r'
}
now_ms() { date +%s%3N; }

say "PHASE wait at 0 s"
if ! timeout 900 "$adb" -s "$serial" wait-for-device; then
  say "FAIL adb never-answered"
  exit 1
fi
timeout 120 "$adb" -s "$serial" root </dev/null >>"$result" 2>&1
sleep 5
timeout 600 "$adb" -s "$serial" wait-for-device
sh_ 60 "settings put system screen_off_timeout 2147483647; svc power stayon true; wm dismiss-keyguard; input keyevent 82"
sh_ 900 "am wait-for-broadcast-idle" >/dev/null 2>&1 || say "FAIL broadcast-idle"
sleep 60

# What the guest draws windows with. `Pipeline=` in gfxinfo is the framework's own word for Skia on OpenGL or on Vulkan.
sh_ 60 "getprop debug.hwui.renderer; getprop ro.hardware.vulkan; getprop ro.hardware.egl; getprop ro.hardware.gralloc; getprop ro.surface_flinger.max_graphics_width" | sed 's/^/GUEST prop /' | tee -a "$result"
sh_ 60 "wm size; wm density" | sed 's/^/GUEST /' | tee -a "$result"
sh_ 120 "dumpsys SurfaceFlinger" >"$out/surfaceflinger.txt" 2>&1
grep -aiE 'GLES|RenderEngine|Vulkan|Skia|composition type' "$out/surfaceflinger.txt" | head -12 | cut -c1-200 | sed 's/^/GUEST sf /' | tee -a "$result"

# Scrolls with the framework's own frame times, after a warm-up scroll so first-use work is out of them.
scroll() { # app-label package start-command swipe-x
  local label=$1 pkg=$2 start_cmd=$3
  sh_ 300 "am force-stop $pkg; input keyevent HOME; sleep 3; $start_cmd" >/dev/null
  sleep 30
  sh_ 120 "input swipe 500 1500 500 500 300; input swipe 500 500 500 1500 300" >/dev/null
  sleep 5
  sh_ 120 "dumpsys gfxinfo $pkg reset" >/dev/null
  local from
  from=$(now_ms)
  for _ in 1 2 3 4 5 6 7 8 9 10; do
    sh_ 120 "input swipe 500 1500 500 500 300"
    sh_ 120 "input swipe 500 500 500 1500 300"
  done
  echo "MS $label-swipes-20 $(($(now_ms) - from))" | tee -a "$result"
  sleep 10
  sh_ 300 "dumpsys gfxinfo $pkg" >"$out/gfxinfo-$label.txt"
  grep -aE '^Pipeline=' "$out/gfxinfo-$label.txt" | head -1 | sed "s/^/GUEST $label /" | tee -a "$result"
  grep -aE '^(Total frames rendered|Janky frames|50th|90th|95th|99th|Number )' "$out/gfxinfo-$label.txt" | head -14 | sed "s/^/GFX $label /" | tee -a "$result"
}
echo "PHASE settings at $((SECONDS - start)) s" | tee -a "$result"
scroll settings com.android.settings "am start -W -a android.settings.SETTINGS"
echo "PHASE launcher at $((SECONDS - start)) s" | tee -a "$result"
home=$(sh_ 60 "cmd package resolve-activity --brief -a android.intent.action.MAIN -c android.intent.category.HOME | tail -1")
say "GUEST home $home"
# Swiping the launcher's all-apps drawer: up from the home screen opens it, then scrolls.
scroll launcher "${home%%/*}" "input keyevent HOME; sleep 2; input swipe 540 2000 540 600 200"
timeout 300 "$adb" -s "$serial" pull /data/local/tmp/screen.png "$out/screen.png" </dev/null >/dev/null 2>&1 || true
sh_ 120 "screencap -p /data/local/tmp/screen.png" >/dev/null 2>&1
timeout 300 "$adb" -s "$serial" pull /data/local/tmp/screen.png "$out/screen.png" </dev/null >/dev/null 2>&1 || say "FAIL pull screen"
echo "PHASE end at $((SECONDS - start)) s" | tee -a "$result"
