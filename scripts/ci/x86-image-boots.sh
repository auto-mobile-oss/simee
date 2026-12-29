#!/usr/bin/env bash
# Boots Google's x86_64 images on simee's own x86 board on KVM, one after the other (#4823):
#
#   scripts/ci/x86-image-boots.sh <emu> <output dir> <image>...
#
# An image is `<api>:<tag>[:<cores>x<ram MB>]`, 4x4096 by default. Each is downloaded, booted from a
# fresh AVD to `sys.boot_completed`, looked at 20 s later (a screenshot that isn't one
# color, native crashes, kernel faults, emu's memory) and deleted. A row per boot goes to
# <output dir>/boots.tsv. Fails if an image didn't boot, drew nothing, or its kernel faulted. An image emu
# itself turns down on a Linux host fails nothing.
set -uo pipefail
emu=${1:?emu} out=${2:?output dir}
shift 2
here=$(dirname "$0")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
port=5554 bad=0 pid=
# An image whose GL needs a host GLES, which emu has none of on Linux (#2239, #2270).
refused="this image draws with the host's GL"
export EMU_X86_BOARD=native
mkdir -p "$out"
adb() { timeout "${limit:-20}" "$adb_bin" -s "emulator-$port" "$@"; }
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT
ms() { date +%s%3N; }

printf 'image\tshape\tboot ms\tdrawn\tcrashes\tkernel faults\tMiB\tnote\n' >"$out/boots.tsv"

# boot <avd> <dir>: prints a row's fields after the shape. Fails if the boot isn't good.
boot() {
  local avd=$1 dir=$2 start took='-' drawn=no crashes faults mib note=
  mkdir -p "$dir"
  start=$(ms)
  "$emu" -avd "$avd" -port "$port" -accel on -profile full -no-audio -verbose -show-kernel -logcat-output "$dir/logcat" >"$dir/log" 2>&1 &
  pid=$!
  # emu's line can follow the guest kernel's text on one line, so it isn't looked for at the start.
  while [ "$took" = - ]; do
    if ! kill -0 "$pid" 2>/dev/null; then
      note="emu exited: $(tail -1 "$dir/log" | tr '\t' ' ' | cut -c1-200)"
      break
    elif grep -aq 'emu: boot completed in' "$dir/log"; then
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
      # In the guest: exec-out would put screencap's warning about a second display before the PNG.
      # A headset's 16 megapixels take a busy runner longer than adb's usual limit.
      limit=90 adb exec-out 'screencap -p 2>/dev/null' >"$dir/screen.png" 2>/dev/null || true
      # An XR headset's screencap gives nothing: the console's picture is what emu shows on its screen.
      [ -s "$dir/screen.png" ] || adb emu screenshot "$(realpath "$dir")/screen.png" >/dev/null 2>&1 || true
      # Why not, for the row: a file that was cut off isn't a screen with nothing on it (#5445).
      if note=$(python3 -I "$here/png-drawn.py" "$dir/screen.png" 10000 2>&1); then
        drawn=yes note=
        break
      fi
      note="screenshot: $(tail -1 <<<"$note" | tr '\t' ' ' | sed 's/^.*screen\.png: //' | cut -c1-200)"
      sleep 4
    done
  else
    adb shell 'getprop; ps -A; dmesg | tail -200' >"$dir/stuck.txt" 2>&1
  fi
  crashes=$(grep -aoE '>>> [^ ]+ <<<' "$dir/logcat" 2>/dev/null | cut -d' ' -f2 | sort | uniq -c | awk '{ printf "%s%s x%s", s, $2, $1; s = ", " }')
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
  # A test image (ATD) has no launcher and draws nothing by design.
  [ "$took" != - ] && [[ $drawn = yes || $dir = *_atd-* ]] && [ "$faults" = 0 ]
}

# provision <api> <tag> <avd> <shape>: the image and an AVD of it; a preview image if it has no
# stable one.
provision() {
  local channel
  for channel in stable canary; do
    "$emu" -provision "$1" -tag "$2" -abi x86_64 -channel "$channel" -create-avd "$3" -no-golden -cores "${4%x*}" -memory "${4#*x}" \
      >"$out/provision.log" 2>&1 && return
    grep -q 'no stable archive' "$out/provision.log" || return
  done
}

"$emu" -version | head -1
for spec in "$@"; do
  IFS=: read -r api tag shape <<<"$spec"
  shape=${shape:-4x4096}
  echo "::group::$spec"
  avd=boot-$RANDOM ok=yes
  if provision "$api" "$tag" "$avd" "$shape"; then
    "$adb_bin" start-server >/dev/null 2>&1
    row=$(boot "$avd" "$out/$api-$tag-$shape") || ok=no
  else
    ok=no
    row=$(printf -- '-\tno\t-\t-\t-\tprovision: %s' "$(tail -1 "$out/provision.log" | cut -c1-200)")
  fi
  printf '%s:%s\t%s\t%s\n' "$api" "$tag" "$shape" "$row" | tee -a "$out/boots.tsv"
  if [ "$ok" = no ] && ! grep -q -e "$refused" <<<"$row"; then
    echo "::error::$spec failed"
    bad=1
  fi
  rm -rf "${ANDROID_AVD_HOME:?}/$avd.avd" "${ANDROID_AVD_HOME:?}/$avd.ini"
  rm -rf "${ANDROID_HOME:?}/system-images"
  echo "::endgroup::"
done
exit "$bad"
