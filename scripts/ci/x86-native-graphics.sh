#!/usr/bin/env bash
# Boots an API 36 x86_64 AVD with graphics on simee's own x86 board on KVM (`EMU_X86_BOARD=native`,
# #4803), with no QEMU: the renderer runs in emu's process, on software Vulkan.
#
#   scripts/ci/x86-native-graphics.sh <emu> <adb> <avd> <output dir>
#
# 1. A first boot to `sys.boot_completed`, the launcher drawn in a screenshot, swipes that change
#    the screen, an app opened that emu's own screenshot shows as Android's does, its list, drawn
#    with Compose, scrolled, and a guest reboot that completes too.
# 2. A stop on SIGINT, in order, and a second boot timed from launch.
# No boot may crash an Android service that draws, or fault the guest kernel.
set -euo pipefail
emu=${1:?emu} adb_bin=${2:?adb} avd=${3:?avd} out=${4:?output dir}
here=$(dirname "$0")
mkdir -p "$out"
export EMU_X86_BOARD=native
# A path that can't run: the native board must not look for QEMU.
export EMU_QEMU=/nonexistent/qemu-system-x86_64
port=5554
adb() { timeout 20 "$adb_bin" -s "emulator-$port" "$@"; }
fail() {
  echo "::error::$1"
  exit 1
}

pid=
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT

# completed <log> <count>: waits for the log's <count>th "boot completed".
completed() {
  for _ in $(seq 1 900); do
    kill -0 "$pid" 2>/dev/null || fail "emu exited before the boot completed"
    [ "$(grep -c '^emu: boot completed in' "$1")" -lt "$2" ] || return 0
    sleep 0.2
  done
  fail "sys.boot_completed not reached in 180 s"
}

# boot <log>: starts emu and waits for `sys.boot_completed`. Sets `pid` and `ms`.
boot() {
  local start
  start=$(date +%s%3N)
  # CI is set, which would boot the lite profile (540x960).
  "$emu" -avd "$avd" -port "$port" -profile full -no-audio -verbose -logcat-output "$1.logcat" >"$1" 2>&1 &
  pid=$!
  completed "$1" 1
  ms=$(($(date +%s%3N) - start))
}

# shot <png> <least bytes> [<like png>]: a screenshot that isn't one color, and shows what `like` does,
# tried for a minute. The boot animation is under 30 KB, the launcher's wallpaper alone over 600.
shot() {
  local until=$(($(date +%s) + 60))
  while [ "$(date +%s)" -lt "$until" ]; do
    if adb exec-out screencap -p >"$1" 2>/dev/null && python3 -I "$here/png-drawn.py" "$@"; then return; fi
    sleep 1
  done
  fail "the screen never showed what $1 should"
}

# host_shows <png>: emu's own screenshot shows what Android's does (kept as <png>), tried for a minute.
# A renderer that doesn't say which buffer it posted last leaves emu on an old frame (#4714).
host_shows() {
  local until=$(($(date +%s) + 60)) host=${1%.png}-host.png
  while [ "$(date +%s)" -lt "$until" ]; do
    if adb exec-out screencap -p >"$1" 2>/dev/null && adb emu screenshot "$(realpath "$out")/${host##*/}" >/dev/null &&
      python3 -I "$here/png-drawn.py" "$host" 0 "$1"; then return; fi
    sleep 1
  done
  fail "emu's screenshot never showed what Android's does ($1)"
}

"$adb_bin" start-server
echo "::group::First boot"
boot "$out/first.log"
echo "boot completed after $ms ms"
echo "$ms" >"$out/first-ms.txt"
sleep 20
shot "$out/launcher.png" 200000
adb shell 'input swipe 360 1100 360 300 300; sleep 2'
shot "$out/drawer.png" 50000
if cmp -s "$out/launcher.png" "$out/drawer.png"; then fail "a swipe up changed nothing on the screen"; fi
for _ in 1 2 3 4 5; do adb shell 'input swipe 360 1000 360 400 200; input swipe 360 400 360 1000 200'; done
adb shell 'input keyevent HOME; dumpsys SurfaceFlinger --latency-clear; dumpsys gfxinfo com.android.launcher3 | sed -n 1,30p' \
  >"$out/gfxinfo.txt" 2>&1 || true
adb shell 'getprop ro.hardware.egl; getprop sys.boot_completed; ip -o -4 addr show eth0' | tr -d '\r' | tee "$out/guest.txt"
# The address is the mobile data call's (#4908).
adb logcat -b radio -d >"$out/radio.txt" || true
grep -q '10\.0\.2\.' "$out/guest.txt" || fail "eth0 has no address"
# Settings' list of all apps is Compose, and opens for root only.
adb root >/dev/null || true
for _ in $(seq 1 50); do
  [ "$(adb shell id -u 2>/dev/null | tr -d '\r')" != 0 ] || break
  sleep 0.2
done
adb shell am start -W -n com.android.settings/.spa.SpaActivity -e spaActivityDestination AllAppList
sleep 3
adb shell dumpsys activity activities | grep ResumedActivity | tee "$out/compose.txt"
grep -q SpaActivity "$out/compose.txt" || fail "the Compose list isn't in front"
shot "$out/compose.png" 20000
host_shows "$out/compose-guest.png"
for _ in 1 2 3 4 5; do adb shell 'input swipe 360 1000 360 300 150'; done
sleep 1
shot "$out/compose-scrolled.png" 20000
if python3 -I "$here/png-drawn.py" "$out/compose-scrolled.png" 0 "$out/compose.png"; then fail "the Compose list didn't scroll"; fi
adb shell 'dumpsys gfxinfo com.android.settings | sed -n 1,30p; input keyevent HOME' >"$out/gfxinfo-compose.txt" 2>&1 || true
echo "::endgroup::"

echo "::group::A guest reboot"
adb reboot
completed "$out/first.log" 2
# The launcher again, not only its wallpaper.
shot "$out/rebooted.png" 200000 "$out/launcher.png"
echo "::endgroup::"

echo "::group::Stop, and a second boot"
start=$(date +%s%3N)
kill -INT "$pid"
rc=0
wait "$pid" || rc=$?
pid=
echo "stopped in $(($(date +%s%3N) - start)) ms, exit $rc"
[ "$rc" = 130 ] || fail "emu exited $rc on SIGINT, not 130"
boot "$out/second.log"
echo "boot completed after $ms ms"
echo "$ms" >"$out/second-ms.txt"
kill -INT "$pid"
wait "$pid" || true
pid=
grep -hE 'renderer|vCPUs started|stopped after|vcpu[0-9]+:|KVM memory slot' "$out/first.log" "$out/second.log" | tee "$out/host.txt"
echo "::endgroup::"

console="${ANDROID_AVD_HOME:?}/$avd.avd/simee/console.log"
if grep -aE 'Kernel panic|BUG:|Oops' "$console"; then fail "the guest kernel faulted"; fi
if grep -ahE 'F DEBUG.*(surfaceflinger|composer|allocator|system_server|systemui)|KVM memory slot:' "$out"/*.logcat "$out"/*.log; then
  fail "a service that draws crashed, or a blob couldn't be mapped"
fi
echo "Android $(cat "$out/first-ms.txt") ms on a first boot, $(cat "$out/second-ms.txt") ms on a second, no QEMU"
