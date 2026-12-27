#!/usr/bin/env bash
# Boots Google's x86_64 images on simee's own x86 board and on QEMU, one after the other (#4823):
#
#   scripts/ci/x86-image-boots.sh <emu> <output dir> <image>...
#
# An image is `<api>:<tag>[:<cores>x<ram MB>]`, 4x4096 by default. Each is downloaded, booted from a
# fresh AVD on each board to `sys.boot_completed`, looked at 20 s later (a screenshot that isn't one
# color, native crashes, kernel faults, emu's memory) and deleted. A row per boot goes to
# <output dir>/boots.tsv. Fails if the native board didn't boot an image, drew nothing, or its kernel
# faulted, and if QEMU never ran an image's kernel on KVM (no QEMU, say: nothing to compare with). An
# image whose kernel QEMU runs but can't boot is a row, not a failure, and an image emu itself turns
# down on a Linux host, whatever the board, fails nothing.
set -uo pipefail
emu=${1:?emu} out=${2:?output dir}
shift 2
here=$(dirname "$0")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
port=5554 bad=0 pid=
# An image whose GL needs a host GLES, which emu has none of on Linux (#2239, #2270).
refused="this image draws with the host's GL"
# An Automotive image before API 36, which needs a sound card that QEMU's board hasn't got.
not_in_qemu="isn't available on the QEMU board"
mkdir -p "$out"
adb() { timeout "${limit:-20}" "$adb_bin" -s "emulator-$port" "$@"; }
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT
ms() { date +%s%3N; }

printf 'image\tshape\tboard\tboot ms\tdrawn\tcrashes\tkernel faults\tMiB\tnote\n' >"$out/boots.tsv"

# boot <board> <avd> <dir>: prints a row's fields after the board. Fails if the boot isn't good, with 2
# if QEMU never ran the guest's kernel on KVM.
boot() {
  local board=$1 avd=$2 dir=$3 start took='-' drawn=no crashes faults mib ran=yes note=
  mkdir -p "$dir"
  start=$(ms)
  if [ "$board" = native ]; then
    # A QEMU that can't run: the native board must not look for one.
    export EMU_X86_BOARD=native EMU_QEMU=/nonexistent
  else
    export EMU_X86_BOARD=qemu
  fi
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
      if python3 -I "$here/png-drawn.py" "$dir/screen.png" 10000 >/dev/null 2>&1; then
        drawn=yes
        break
      fi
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
  # emu's line for the QEMU it starts, and a kernel's time stamp on the console.
  if [ "$board" = qemu ] && ! { grep -aqE 'software mode: QEMU .* guest CPU on KVM' "$dir/log" && grep -aqE '\[ *[0-9]+\.[0-9]{6}\]' "$dir/log"; }; then
    ran=no
  fi
  gzip -f "$dir/log" "$dir/logcat" 2>/dev/null
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$took" "$drawn" "${crashes:-none}" "$faults" "${mib:--}" "$note"
  [ "$ran" = yes ] || return 2
  # A test image (ATD) has no launcher and draws nothing by design.
  [ "$took" != - ] && [[ $drawn = yes || $dir = *_atd-* ]] && [ "$faults" = 0 ]
}

# provision <board> <api> <tag> <avd> <shape>: the image and an AVD of it; a preview image if it has no
# stable one. The board is named because emu fetches a QEMU only for a board that needs one.
provision() {
  local board=$1 channel
  shift
  for channel in stable canary; do
    EMU_X86_BOARD=$board "$emu" -provision "$1" -tag "$2" -abi x86_64 -channel "$channel" -create-avd "$3" -no-golden -cores "${4%x*}" -memory "${4#*x}" \
      >"$out/provision.log" 2>&1 && return
    grep -q 'no stable archive' "$out/provision.log" || return
  done
}

"$emu" -version | head -1
for spec in "$@"; do
  IFS=: read -r api tag shape <<<"$spec"
  shape=${shape:-4x4096}
  echo "::group::$spec"
  for board in native qemu; do
    avd=$board-$RANDOM ok=0
    if provision "$board" "$api" "$tag" "$avd" "$shape"; then
      "$adb_bin" start-server >/dev/null 2>&1
      row=$(boot "$board" "$avd" "$out/$api-$tag-$shape/$board") || ok=$?
    else
      ok=2
      row=$(printf -- '-\tno\t-\t-\t-\tprovision: %s' "$(tail -1 "$out/provision.log" | cut -c1-200)")
    fi
    printf '%s:%s\t%s\t%s\t%s\n' "$api" "$tag" "$shape" "$board" "$row" | tee -a "$out/boots.tsv"
    if [ "$ok" = 0 ] || grep -q -e "$refused" -e "$not_in_qemu" <<<"$row"; then
      :
    elif [ "$board" = qemu ]; then
      if [ "$ok" = 2 ]; then
        echo "::error::$spec: QEMU never ran the guest on KVM, so there is nothing to compare with"
        bad=1
      fi
    else
      echo "::error::$spec: the native board failed"
      bad=1
    fi
    rm -rf "${ANDROID_AVD_HOME:?}/$avd.avd" "${ANDROID_AVD_HOME:?}/$avd.ini"
  done
  rm -rf "${ANDROID_HOME:?}/system-images"
  echo "::endgroup::"
done
exit "$bad"
