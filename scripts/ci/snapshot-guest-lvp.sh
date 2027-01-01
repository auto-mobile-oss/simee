#!/usr/bin/env bash
# Spike for simee#173, on a bench branch only: does an API 36 SDK image on emu's x86 board draw with
# simee's Android lavapipe inside the guest, in place of vulkan.ranchu, and how does it compare with
# the host renderer? Records what it finds in <out>; a step that fails is a finding, not a failure.
#
#   scripts/ci/snapshot-guest-lvp.sh <emu> <adb> <avd> <out>
set -uo pipefail
emu=${1:?emu} adb_bin=${2:?adb} avd=${3:?avd} out=${4:?output dir}
here=$(dirname "$0")
mkdir -p "$out"
export EMU_X86_BOARD=native
port=5554
adb() { timeout "${limit:-30}" "$adb_bin" -s "emulator-$port" "$@"; }
pid=
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT

booted() {
  local until=$(($(date +%s) + ${1:-240}))
  while [ "$(date +%s)" -lt "$until" ]; do
    [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && return
    kill -0 "$pid" 2>/dev/null || return 1
    sleep 2
  done
  return 1
}

# look <name>: what draws, whether the screen is drawn, and frame statistics of a scrolled list.
look() {
  local d=$out/$1
  mkdir -p "$d"
  adb shell 'getprop | grep -E "ro.hardware|egl|vulkan|gralloc|hwcomposer"' >"$d/props.txt" 2>&1
  adb shell 'ls -lZ /vendor/lib64/hw /vendor/bin/hw' >"$d/vendor.txt" 2>&1
  adb shell 'cmd gpu vkjson' >"$d/vkjson.txt" 2>&1
  grep -o '"deviceName": *"[^"]*"' "$d/vkjson.txt" | head -3
  adb shell 'dumpsys SurfaceFlinger' >"$d/surfaceflinger.txt" 2>&1
  adb shell 'for p in surfaceflinger system_server com.android.systemui; do echo "== $p"; grep -i "vulkan\|lvp" /proc/$(pidof $p)/maps | awk "{print \$5, \$6, \$7}" | sort -u; done' >"$d/maps.txt" 2>&1
  cat "$d/maps.txt"
  adb shell 'input keyevent HOME; sleep 10'
  adb exec-out screencap -p >"$d/launcher.png" 2>/dev/null
  python3 -I "$here/png-drawn.py" "$d/launcher.png" 50000 >"$d/drawn.txt" 2>&1 && echo "$1: launcher drawn" || echo "$1: launcher NOT drawn"
  adb shell 'am start -W -n com.android.settings/.Settings; sleep 10; dumpsys gfxinfo com.android.settings reset' >/dev/null 2>&1
  for _ in $(seq 1 10); do
    adb shell 'input swipe 360 1000 360 300 300; sleep 1; input swipe 360 300 360 1000 300; sleep 1'
  done
  adb shell 'dumpsys gfxinfo com.android.settings' >"$d/gfxinfo.txt" 2>&1
  adb exec-out screencap -p >"$d/settings.png" 2>/dev/null
  adb logcat -d >"$d/logcat.txt" 2>&1
  adb logcat -c >/dev/null 2>&1
}

"$adb_bin" start-server
"$emu" -avd "$avd" -port "$port" -profile full -no-audio -verbose -logcat-output "$out/emu-logcat" >"$out/emu.log" 2>&1 &
pid=$!
booted || { echo "::error::the baseline boot did not complete"; exit 1; }
sleep 30
echo "== host renderer"
look host

echo "== guest lavapipe"
# simee-lavapipe's newest build; main still pins -3 (simee#6565).
release=android-lavapipe-26.2.8-4
file=$release-android-x86_64.tar.gz
sha=231afe9fceaf4ebfac6f88c31874f86b22ee3abbc0ed80057fc44b4911f2bbc5
work=$(mktemp -d)
curl -fsSL -o "$work/lvp.tar.gz" "https://github.com/auto-mobile-oss/mesa/releases/download/$release/$file"
echo "$sha  $work/lvp.tar.gz" | sha256sum -c - || exit 1
tar -xzf "$work/lvp.tar.gz" -C "$work" || exit 1
lvp=$(find "$work" -name vulkan.lvp.so | head -1)
[ -n "$lvp" ] || { tar -tzf "$work/lvp.tar.gz"; exit 1; }
adb root >/dev/null
sleep 3
limit=120 adb push "$lvp" /data/local/tmp/vulkan.lvp.so || exit 1
adb shell 'setenforce 0; chmod 644 /data/local/tmp/vulkan.lvp.so
  chcon u:object_r:same_process_hal_file:s0 /data/local/tmp/vulkan.lvp.so
  stop; sleep 3
  nsenter -t 1 -m -- mount -o bind /data/local/tmp/vulkan.lvp.so /vendor/lib64/hw/vulkan.ranchu.so
  cmp /data/local/tmp/vulkan.lvp.so /vendor/lib64/hw/vulkan.ranchu.so && echo SWAPPED
  ls -lZ /vendor/lib64/hw/vulkan.ranchu.so
  setprop sys.boot_completed 0; logcat -c; start' 2>&1 | tee "$out/swap.txt"
grep -q SWAPPED "$out/swap.txt" || { echo "::error::the driver wasn't swapped"; exit 1; }
if booted 420; then echo "guest: boot completed with lavapipe"; else echo "guest: NO boot completed with lavapipe"; fi
sleep 60
look guest
kill -INT "$pid" 2>/dev/null
wait "$pid"
pid=
grep -hE 'FATAL|Fatal signal|>>> |vulkan|Vulkan|lvp|gralloc|Gralloc' "$out/guest/logcat.txt" | head -150
