#!/usr/bin/env bash
# Boots Android 15 in simee's container on this host (#210) and checks that it works: adb, the network, a drawn
# home screen and Settings. Usage: container-boot.sh OUT (logs and screenshots go there). Needs binder, adb and an
# unprivileged user; crates/emu-container's example `boot` and helper built in target/release. It downloads the
# pinned image (about 0.7 GB). Not a benchmark: the times it prints are a shared runner's.
set -euo pipefail
out=${1:?usage: container-boot.sh OUT}
port=5561 s=127.0.0.1:5561 budget=${CONTAINER_BOOT_BUDGET:-180}
mkdir -p "$out"
work=$(mktemp -d)
chmod o+x "$work" # the container's root is another user
ash() { timeout 30 adb -s "$s" shell "$@" 2>&1 | tr -d '\r'; }
finish() {
  local status=$?
  if [ "$status" -ne 0 ]; then
    timeout 30 adb -s "$s" logcat -d -b all >"$out/logcat.txt" 2>&1 || true
    ash 'getprop; ps -A' >"$out/state.txt" || true
    tail -60 "$work/device-files/boot.log" 2>/dev/null || true
  fi
  cp "$work/device-files/boot.log" "$out/" 2>/dev/null || true
  [ -z "${pid:-}" ] || kill -INT "$pid" 2>/dev/null || true
  exit "$status"
}
trap finish EXIT

target/release/examples/boot "$work/device-files" "$port" 1200 >"$out/launcher.txt" 2>&1 &
pid=$!
for _ in $(seq 1200); do
  grep -q '^started' "$out/launcher.txt" && break
  kill -0 "$pid" 2>/dev/null || break
  sleep 0.5
done
cat "$out/launcher.txt"
grep -q '^started' "$out/launcher.txt" || { echo "::error::the container didn't start" && exit 1; }
du -sh "$work"/device-files/*/rootfs/simee 2>/dev/null || true

start=$SECONDS booted=''
while [ $((SECONDS - start)) -lt "$budget" ]; do
  kill -0 "$pid" 2>/dev/null || { cat "$out/launcher.txt" && echo "::error::the container ended while booting" && exit 1; }
  timeout 5 adb connect "$s" >/dev/null 2>&1 || true
  [ "$(timeout 5 adb -s "$s" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && booted=1 && break
  sleep 0.5
done
[ -n "$booted" ] || { echo "::error::Android didn't finish booting in $budget s" && exit 1; }
echo "booted in $((SECONDS - start)) s: Android $(ash getprop ro.build.version.release), $(ash getprop ro.product.cpu.abi)"

ash id >"$out/id.txt" || true
grep -q '^uid=' "$out/id.txt" || { echo "::error::adb shell doesn't work" && exit 1; }
# Without an address of its own the guest has no network at all.
ash ip -4 addr show eth0 >"$out/net.txt" || true
grep -q 'inet ' "$out/net.txt" || { echo "::error::no address on eth0" && exit 1; }

# A screen that was drawn holds more than one color, so its PNG isn't tiny.
shot() {
  for _ in $(seq 20); do
    timeout 60 adb -s "$s" exec-out screencap -p >"$out/$1.png"
    [ "$(stat -c %s "$out/$1.png")" -gt 15000 ] && echo "$1: $(stat -c %s "$out/$1.png") bytes" && return
    sleep 1
  done
  echo "::error::$1 looks blank" && return 1
}
# Settings' own stand-in shows "Phone is starting" until the launcher takes over.
home=''
for _ in $(seq 60); do
  ash dumpsys activity activities >"$out/activities.txt" || true
  home=$(grep -m1 ResumedActivity "$out/activities.txt" || true)
  [[ -n $home && $home != *FallbackHome* ]] && break
  sleep 1
done
echo "home: $home"
[[ $home == *[Ll]auncher* ]] || { echo "::error::the launcher isn't in front" && exit 1; }
sleep 2
shot home
ash am start -W -a android.settings.SETTINGS | tee "$out/settings.txt"
grep -q '^Status: ok' "$out/settings.txt" || { echo "::error::Settings didn't start" && exit 1; }
sleep 3
shot settings
crashed=$(timeout 30 adb -s "$s" logcat -d -b crash | grep -E 'FATAL EXCEPTION|Fatal signal' || true)
[ -z "$crashed" ] || echo "::warning::crashes in the log: $(echo "$crashed" | head -3 | tr '\n' ' ')"
echo "ANDROID WORKS IN THE CONTAINER"
