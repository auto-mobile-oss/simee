#!/usr/bin/env bash
# Boots Google's x86_64 images on simee's own x86 board and on QEMU, one after the other (#4823):
#
#   scripts/ci/x86-image-boots.sh <emu> <output dir> <image>...
#
# An image is `<api>:<tag>[:<cores>x<ram MB>]`, 4x4096 by default. Each is downloaded, booted from a
# fresh AVD on each board to `sys.boot_completed`, looked at 20 s later (a screenshot that isn't one
# color, native crashes, kernel faults, emu's memory) and deleted. A row per boot goes to
# <output dir>/boots.tsv. Fails if the native board didn't boot an image, drew nothing, or its kernel
# faulted; not for an image emu itself turns down on a Linux host, whatever the board.
set -uo pipefail
emu=${1:?emu} out=${2:?output dir}
shift 2
here=$(dirname "$0")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
port=5554 bad=0 pid=
# An image whose GL needs a host GLES, which emu has none of on Linux (#2239, #2270).
refused="this image draws with the host's GL"
mkdir -p "$out"
adb() { timeout 20 "$adb_bin" -s "emulator-$port" "$@"; }
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT
ms() { date +%s%3N; }

printf 'image\tshape\tboard\tboot ms\tdrawn\tcrashes\tkernel faults\tMiB\tnote\n' >"$out/boots.tsv"

# boot <board> <avd> <dir>: prints a row's fields after the board. Fails if the boot isn't good.
boot() {
  local board=$1 avd=$2 dir=$3 start took='-' drawn=no crashes faults mib note=
  mkdir -p "$dir"
  start=$(ms)
  if [ "$board" = native ]; then
    # A QEMU that can't run: the native board must not look for one.
    export EMU_X86_BOARD=native EMU_QEMU=/nonexistent
  fi
  "$emu" -avd "$avd" -port "$port" -profile full -no-audio -verbose -show-kernel -logcat-output "$dir/logcat" >"$dir/log" 2>&1 &
  pid=$!
  while [ "$took" = - ]; do
    if ! kill -0 "$pid" 2>/dev/null; then
      note="emu exited: $(tail -1 "$dir/log" | tr '\t' ' ' | cut -c1-200)"
      break
    elif grep -aq '^emu: boot completed in' "$dir/log"; then
      took=$(($(ms) - start))
    elif [ $(($(ms) - start)) -gt 180000 ]; then
      note="no boot in 180 s"
      break
    fi
    sleep 0.2
  done
  if [ "$took" != - ]; then
    sleep 20
    for _ in 1 2 3 4 5; do
      if adb exec-out screencap -p >"$dir/screen.png" 2>/dev/null && python3 -I "$here/png-drawn.py" "$dir/screen.png" 10000 >/dev/null 2>&1; then
        drawn=yes
        break
      fi
      sleep 4
    done
  else
    adb shell 'getprop; ps -A; dmesg | tail -200' >"$dir/stuck.txt" 2>&1
  fi
  crashes=$(grep -a 'F DEBUG *:.*>>>' "$dir/logcat" 2>/dev/null | sed 's/.*>>> \(.*\) <<<.*/\1/' | sort | uniq -c | awk '{ printf "%s%s x%s", s, $2, $1; s = ", " }')
  faults=$(grep -acE 'Kernel panic|BUG:|Oops|soft lockup|rcu.*stall' "$dir/log")
  mib=$(awk '/^VmRSS/ { print int($2 / 1024) }' "/proc/$pid/status" 2>/dev/null)
  if kill -INT "$pid" 2>/dev/null; then
    for _ in $(seq 1 75); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.2
    done
    if kill -KILL "$pid" 2>/dev/null; then note="$note didn't stop on SIGINT"; fi
  fi
  wait "$pid" 2>/dev/null
  pid=
  gzip -f "$dir/log" "$dir/logcat" 2>/dev/null
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$took" "$drawn" "${crashes:-none}" "$faults" "${mib:--}" "$note"
  [ "$took" != - ] && [ "$drawn" = yes ] && [ "$faults" = 0 ]
}

"$emu" -version | head -1
for spec in "$@"; do
  IFS=: read -r api tag shape <<<"$spec"
  shape=${shape:-4x4096}
  echo "::group::$spec"
  for board in native qemu; do
    avd=$board-$RANDOM ok=0
    if "$emu" -provision "$api" -tag "$tag" -abi x86_64 -create-avd "$avd" -no-golden -cores "${shape%x*}" -memory "${shape#*x}" >"$out/provision.log" 2>&1; then
      "$adb_bin" start-server >/dev/null 2>&1
      row=$(boot "$board" "$avd" "$out/$api-$tag-$shape/$board") || ok=1
    else
      ok=1
      row=$(printf -- '-\tno\t-\t-\t-\tprovision: %s' "$(tail -1 "$out/provision.log" | cut -c1-200)")
    fi
    printf '%s:%s\t%s\t%s\t%s\n' "$api" "$tag" "$shape" "$board" "$row" | tee -a "$out/boots.tsv"
    if [ "$ok$board" = 1native ] && ! grep -q "$refused" <<<"$row"; then
      echo "::error::$spec: the native board failed"
      bad=1
    fi
    rm -rf "${ANDROID_AVD_HOME:?}/$avd.avd" "${ANDROID_AVD_HOME:?}/$avd.ini"
  done
  rm -rf "${ANDROID_HOME:?}/system-images"
  echo "::endgroup::"
done
exit "$bad"
