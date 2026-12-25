#!/usr/bin/env bash
# Boots one x86_64 image on several machines in turn and collects what the guest sees of each
# (#4822): simee's own board, QEMU with emu's devices, and the SDK's emulator.
#
#   scripts/ci/x86-guest-compare.sh <adb> <avd prefix> <sysimg> <output dir> <drift seconds> <machine>...
#
# A machine is `native=<emu>`, `qemu=<emu>` or `stock=<SDK dir with emulator/>`. Each gets a fresh AVD
# and boots it to `sys.boot_completed`; then scripts/ci/x86-guest-collect.sh runs as root in the
# guest and its files land in <output dir>/<machine>. The guest's clocks are read against the host's
# before and after <drift seconds> (a minute at most, except on the first machine), and fail the
# script when they gained or lost over 50 ms beyond what reading them takes.
#
# scripts/ci/x86-guest-diff.py then compares the machines.
set -euo pipefail
adb_bin=${1:?adb} prefix=${2:?avd prefix} image=${3:?sysimg} out=${4:?output dir} drift=${5:?drift seconds}
shift 5
here=$(dirname "$0")
port=5554
mkdir -p "$out"
adb() { timeout 60 "$adb_bin" -s "emulator-$port" "$@"; }
fail() {
  echo "::error::$1"
  exit 1
}
pid=
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT

# clocks: the host's monotonic ms, then the guest's uptime and wall clock in ms, from the fastest of
# 20 round trips.
clocks() {
  local a b g best=1000000 line=
  for _ in $(seq 20); do
    a=$(awk '{ printf "%d", $1 * 1000 }' /proc/uptime)
    # shellcheck disable=SC2016 # the guest expands these
    g=$(adb shell 'read -r u _ </proc/uptime; echo "$u $(date +%s%3N)"' | tr -d '\r')
    b=$(awk '{ printf "%d", $1 * 1000 }' /proc/uptime)
    [ $((b - a)) -ge "$best" ] || best=$((b - a)) line="$(((a + b) / 2)) $(echo "$g" | awk '{ printf "%d %s", $1 * 1000, $2 }') $best"
  done
  echo "$line"
}

"$adb_bin" start-server
bad=0
for machine in "$@"; do
  name=${machine%%=*} what=${machine#*=}
  dir=$out/$name avd=$prefix-$name
  mkdir -p "$dir"
  echo "::group::$name"
  creator=$what
  [ "$name" != stock ] || creator=${EMU:?EMU makes the AVD}
  "$creator" -create-avd "$avd" -sysdir "$image" -no-golden
  start=$(date +%s%3N)
  case $name in
    native) EMU_X86_BOARD=native EMU_QEMU=/nonexistent "$what" -avd "$avd" -port "$port" -profile full -no-audio -verbose >"$dir/host.log" 2>&1 & ;;
    qemu) EMU_X86_BOARD=qemu "$what" -avd "$avd" -port "$port" -profile full -no-audio -verbose >"$dir/host.log" 2>&1 & ;;
    stock)
      ANDROID_HOME=$what ANDROID_SDK_ROOT=$what "$what/emulator/emulator" -avd "$avd" -port "$port" -no-window -no-audio \
        -no-snapshot -no-boot-anim -accel on -gpu swiftshader_indirect -verbose >"$dir/host.log" 2>&1 &
      ;;
    *) fail "no machine is called $name" ;;
  esac
  pid=$!
  until [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; do
    kill -0 "$pid" 2>/dev/null || {
      tail -50 "$dir/host.log"
      fail "$name exited before the boot completed"
    }
    [ $(($(date +%s%3N) - start)) -lt 240000 ] || {
      tail -50 "$dir/host.log"
      fail "$name: no boot in 240 s"
    }
    sleep 0.5
  done
  echo "boot completed after $(($(date +%s%3N) - start)) ms"
  sleep 15
  adb root >/dev/null || true
  for _ in $(seq 1 50); do
    [ "$(adb shell id -u 2>/dev/null | tr -d '\r')" != 0 ] || break
    sleep 0.2
  done
  adb push "$here/x86-guest-collect.sh" /data/local/tmp/collect.sh >/dev/null
  clocks >"$dir/drift"
  adb shell sh /data/local/tmp/collect.sh /data/local/tmp/facts 2>"$dir/collect.err" || true
  adb pull /data/local/tmp/facts "$dir/facts" >/dev/null
  sleep "$drift"
  clocks >>"$dir/drift"
  awk 'NR == 1 { h = $1; u = $2; w = $3 } END { printf "over %.1f s the guest'"'"'s uptime gained %d ms and its wall clock %d ms (read within %d ms)\n", ($1 - h) / 1000, $2 - u - ($1 - h), $3 - w - ($1 - h), $4 }' "$dir/drift" | tee "$dir/drift.txt"
  kill -INT "$pid"
  for _ in $(seq 1 100); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  kill -KILL "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  pid=
  echo "::endgroup::"
  if ! awk 'NR == 1 { h = $1; u = $2; w = $3 } { if ($4 > r) r = $4 } END { d = $1 - h; a = $2 - u - d; b = $3 - w - d; m = 50 + 2 * r; exit !(a <= m && a >= -m && b <= m && b >= -m) }' "$dir/drift"; then
    echo "::error::$name: $(cat "$dir/drift.txt")"
    bad=1
  fi
  [ "$drift" -le 60 ] || drift=60
done
exit "$bad"
