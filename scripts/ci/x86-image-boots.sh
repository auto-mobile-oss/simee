#!/usr/bin/env bash
# Boots Google's x86_64 images on simee's own x86 board and on QEMU, one after the other (#4823), or on that board with
# simee's own CPU translator beside KVM (#4841):
#
#   [ARMS="kvm soft"] [BOOT_LIMIT=1500] scripts/ci/x86-image-boots.sh <emu> <output dir> <image>...
#
# An image is `<api>:<tag>[:<cores>x<ram MB>]`, 4x4096 by default. Each is downloaded, booted from a
# fresh AVD on each board to `sys.boot_completed`, looked at 20 s later (a screenshot that isn't one
# color, native crashes, kernel faults, emu's memory) and deleted. A row per boot goes to
# <output dir>/boots.tsv; one that failed says how far it came and what failed first. Fails if any board but
# QEMU didn't boot an image, drew nothing, or its kernel faulted; not for an image emu itself turns down on a
# Linux host, whatever the board.
#
# ARMS picks the boards: kvm (`native` in the table, and always first), soft (the translator), interpreter, check
# (every block compared with the interpreter) and qemu. The translator's get BOOT_LIMIT seconds to boot, and longer waits.
#
# It deletes the AVDs and the images it made, nothing else. It won't start in an SDK that has one of the
# images already, except on a runner of GitHub's.
#
# Sourced, it only defines its functions.
set -uo pipefail
here=$(dirname "${BASH_SOURCE[0]}")
port=5554 pid=
# An image whose GL needs a host GLES, which emu has none of on Linux (#2239, #2270).
refused="this image draws with the host's GL"
# Images neither board boots, by issue: 36's 16 KB page image (#4968).
known=' 36:google_apis_ps16k '
faults='Kernel panic|BUG:|Oops|soft lockup|rcu.*stall'
ms() { date +%s%3N; }

# boards [<arm>...]: the boards of these arms, KVM first, so that a later one's failure has its comparison.
boards() {
  local arm first='' rest=''
  [ $# -gt 0 ] || set -- kvm qemu
  for arm in "$@"; do
    case $arm in
      kvm) first=native ;;
      soft | interpreter | check | qemu) rest="$rest $arm" ;;
      kvm@*)
        echo "ARMS: $arm: a slowed KVM is for the soak (scripts/ci/x86-soak.py), not for the images" >&2
        return 2
        ;;
      *)
        echo "ARMS: $arm: use kvm, soft, interpreter, check or qemu" >&2
        return 2
        ;;
    esac
  done
  echo "$first$rest"
}

# for_board <board>: sets what emu's environment has for it, how long a boot may take, the seconds before the first look
# at the screen, for more looks after five, for one adb command and for a stop.
for_board() {
  vars=(EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu-system-x86_64) # Our board must not look for a QEMU.
  limit=180 settle=20 looks=0 patience=20 stopping=15
  case $1 in
    qemu) vars=(EMU_X86_BOARD=qemu) && return ;;
    native) vars+=(EMU_X86_CPU=kvm) && return ;;
    check) vars+=(EMU_X86_CPU=soft EMU_X86_CHECK=1) ;;
    *) vars+=("EMU_X86_CPU=$1") ;;
  esac
  limit=${BOOT_LIMIT:-1500} settle=60 looks=180 patience=90 stopping=60
}

# logcat_of <dir>: the whole logcat, the parts it was rolled into first.
logcat_of() {
  local part
  for part in "$1"/logcat.3 "$1"/logcat.2 "$1"/logcat.1 "$1"/logcat; do
    [ ! -f "$part" ] || cat "$part"
  done
}

# android_logs <dir>: the guest's logcat over adb where emu's file is empty, since a build that isn't debuggable doesn't let
# init run logcat (Play, TV and Wear images), and what Android itself kept of crashes and ANRs.
android_logs() {
  [ -s "$1/logcat" ] || adb logcat -d -v threadtime >"$1/logcat" 2>/dev/null || true
  adb shell dumpsys dropbox --print >"$1/dropbox" 2>/dev/null || true
}

# on_kvm <pid>: whether it or a process that it started has KVM open: /dev/kvm, or a VM or vCPU made with it.
on_kvm() {
  local child
  [ -z "$(find "/proc/$1/fd" \( -lname /dev/kvm -o -lname 'anon_inode:kvm-*' \) 2>/dev/null)" ] || return 0
  for child in $(pgrep -P "$1"); do
    ! on_kvm "$child" || return 0
  done
  return 1
}

# reached <dir>: the last stage of a boot that its logs show.
reached() {
  if grep -aqE 'START u0 .*android\.intent\.category\.HOME' < <(logcat_of "$1"); then
    echo "the launcher's start"
  elif grep -aqF 'Entered the Android system server!' < <(logcat_of "$1"); then
    echo system_server
  elif grep -aqF "starting service 'bootanim'" "$1/log"; then
    echo 'the boot animation'
  elif grep -aqF 'START com.android.internal.os.ZygoteInit' < <(logcat_of "$1") || grep -aqF "starting service 'zygote'" "$1/log"; then
    echo zygote
  elif grep -aqF 'init second stage started' "$1/log"; then
    echo "init's second stage"
  elif grep -aqF 'init first stage started' "$1/log"; then
    echo "init's first stage"
  elif grep -aqF '] Linux version' "$1/log"; then
    echo 'the kernel'
  else
    echo 'no line from the kernel'
  fi
}

# failure <dir>: the first thing its logs say went wrong: the kernel's fault, emu's own error, then Android's.
failure() {
  local line why
  line=$(grep -aoE -m1 "($faults|general protection|segfault at).*" "$1/log") ||
    line=$(grep -aoE -m1 'emu: (error|guest fault): .*|panicked at .*' "$1/log") ||
    line=$(grep -aoE -m1 'Fatal signal .*|WATCHDOG KILLING .*|FATAL EXCEPTION.*|ANR in .*' < <(logcat_of "$1")) ||
    line=$(grep -aoE -m1 "init: (Service '[^']*' .*received signal [1-8]\b|.*[Ff]atal|.*[Rr]ebooting).*" "$1/log") || # 9: init's own.
    return 0
  if [[ $line = 'Fatal signal'* ]]; then
    # Its last name is the process's; what it aborted for is in its tombstone, further down.
    why=$(grep -aoE -m1 'Abort message: .*' < <(logcat_of "$1")) || why=
    line="$(sed -E 's/, code .* pid [0-9]+ \((.*)\).*/ in \1/' <<<"$line")${why:+, $why}"
  fi
  tr '\t' ' ' <<<"$line" | cut -c1-200
}

# boot <board> <avd> <dir>: sets `row` to a row's fields after the board. Fails if the boot isn't good.
boot() {
  local board=$1 avd=$2 dir=$3 start took='-' drawn=no crashes faulted mib note='' first until tries=0 vars limit settle looks patience stopping
  for_board "$board"
  mkdir -p "$dir"
  start=$(ms)
  # Beside a slow CPU, every board gets Android's timeouts stretched, as QEMU's does by itself.
  [ -z "${ARMS:-}" ] || vars+=(EMU_TIMEOUT_MULTIPLIER=10)
  echo "${vars[*]}" >"$dir/environment"
  env "${vars[@]}" "$emu" -avd "$avd" -port "$port" -profile full -no-audio -verbose -show-kernel -logcat-output "$dir/logcat" >"$dir/log" 2>&1 &
  pid=$!
  # emu's line can follow the guest kernel's text on one line, so it isn't looked for at the start.
  while [ "$took" = - ]; do
    if grep -aq 'emu: boot completed in' "$dir/log"; then
      took=$(($(ms) - start))
    elif ! kill -0 "$pid" 2>/dev/null; then
      note="emu exited: $(tail -1 "$dir/log" | tr '\t' ' ' | cut -c1-200)"
      break
    elif [ $(($(ms) - start)) -gt $((limit * 1000)) ]; then
      note="no boot in $limit s"
      break
    fi
    sleep 0.2
  done
  # A board that isn't on the CPU it was asked for shows nothing.
  if [ "$took" != - ]; then
    if [ "$board" = native ]; then
      on_kvm "$pid" || took=- note='not the board asked for: emu has not opened KVM'
    elif on_kvm "$pid"; then
      took=- note='not the board asked for: emu runs it on KVM'
    fi
  fi
  if [ "$took" != - ]; then
    sleep "$settle"
    echo "the guest's ro.hw_timeout_multiplier: $(adb shell getprop ro.hw_timeout_multiplier 2>/dev/null | tr -d '\r')" >>"$dir/environment"
    [ -z "${ARMS:-}" ] || echo "$board: $(xargs <"$dir/environment")"
    until=$((SECONDS + looks))
    while [ $((tries += 1)) -le 5 ] || [ "$SECONDS" -lt "$until" ]; do
      # In the guest: exec-out would put screencap's warning about a second display before the PNG.
      adb exec-out 'screencap -p 2>/dev/null' >"$dir/screen.png" 2>/dev/null || true
      # An XR headset's screencap gives nothing: the console's picture is what emu shows on its screen.
      [ -s "$dir/screen.png" ] || adb emu screenshot "$(realpath "$dir")/screen.png" >/dev/null 2>&1 || true
      if python3 -I "$here/png-drawn.py" "$dir/screen.png" 10000 >/dev/null 2>&1; then
        drawn=yes
        break
      fi
      sleep 4
    done
    android_logs "$dir"
  else
    kill -0 "$pid" 2>/dev/null && android_logs "$dir"
    kill -0 "$pid" 2>/dev/null && adb shell 'getprop; ps -A; dmesg | tail -200' >"$dir/stuck.txt" 2>&1
    if [[ $note != *"$refused"* ]]; then
      first=$(failure "$dir")
      [[ $note != *"$first"* ]] || first=
      note="$note; reached $(reached "$dir")${first:+; first: $first}"
    fi
  fi
  crashes=$(logcat_of "$dir" | grep -aoE '>>> [^ ]+ <<<' | cut -d' ' -f2 | sort | uniq -c | awk '{ printf "%s%s x%s", s, $2, $1; s = ", " }')
  faulted=$(grep -acE "$faults" "$dir/log")
  mib=$(awk '/^VmRSS/ { print int($2 / 1024) }' "/proc/$pid/status" 2>/dev/null)
  if kill -INT "$pid" 2>/dev/null; then
    for _ in $(seq 1 $((stopping * 5))); do
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.2
    done
    if kill -KILL "$pid" 2>/dev/null; then note="${note:+$note; }didn't stop on SIGINT"; fi
  fi
  wait "$pid" 2>/dev/null
  pid=
  gzip -f "$dir/log" "$dir/logcat" "$dir/dropbox" 2>/dev/null
  row=$(printf '%s\t%s\t%s\t%s\t%s\t%s' "$took" "$drawn" "${crashes:-none}" "$faulted" "${mib:--}" "$note")
  # A test image (ATD) has no launcher and draws nothing by design.
  [ "$took" != - ] && [[ $drawn = yes || $dir = *_atd-* ]] && [ "$faulted" = 0 ]
}

# provision <api> <tag> <avd> <shape>: the image and an AVD of it; a preview image if it has no stable one.
provision() {
  local channel
  for channel in stable canary; do
    "$emu" -provision "$1" -tag "$2" -abi x86_64 -channel "$channel" -create-avd "$3" -no-golden -cores "${4%x*}" -memory "${4#*x}" \
      >"$out/provision.log" 2>&1 && return
    grep -q 'no stable archive' "$out/provision.log" || return
  done
}

# images <tag>: the directories of the SDK's x86_64 images with this tag.
images() {
  find "${ANDROID_HOME:?}/system-images" -mindepth 3 -maxdepth 3 -type d -path "*/$1/x86_64" 2>/dev/null | sort
}

# try <image>: a row for each board. Fails if one of ours failed that shouldn't.
try() {
  local spec=$1 api tag shape board avd ok bad=0 had dir row
  IFS=: read -r api tag shape <<<"$spec"
  shape=${shape:-4x4096}
  had=$(images "$tag")
  for board in $boards; do
    avd=$board-$RANDOM ok=0
    while [ -e "${ANDROID_AVD_HOME:?}/$avd.avd" ] || [ -e "$ANDROID_AVD_HOME/$avd.ini" ]; do avd=$board-$RANDOM; done
    if provision "$api" "$tag" "$avd" "$shape"; then
      "$adb_bin" start-server >/dev/null 2>&1
      boot "$board" "$avd" "$out/$api-$tag-$shape/$board" || ok=1
    else
      ok=1
      row=$(printf -- '-\tno\t-\t-\t-\tprovision: %s' "$(tail -1 "$out/provision.log" | cut -c1-200)")
    fi
    printf '%s:%s\t%s\t%s\t%s\n' "$api" "$tag" "$shape" "$board" "$row" | tee -a "$out/boots.tsv"
    if [ "$ok" = 1 ] && [ "$board" != qemu ] && ! grep -qF "$refused" <<<"$row"; then
      if [[ $known = *" $api:$tag "* ]]; then
        echo "::warning::$spec: the $board board failed, as it is known to"
      else
        echo "::error::$spec: the $board board failed"
        bad=1
      fi
    fi
    rm -rf "${ANDROID_AVD_HOME:?}/$avd.avd" "${ANDROID_AVD_HOME:?}/$avd.ini"
  done
  # Only an image that this one brought.
  while read -r dir; do
    if [ -n "$dir" ] && ! grep -qxF "$dir" <<<"$had"; then
      rm -rf "$dir"
      rmdir "$(dirname "$dir")" "$(dirname "$(dirname "$dir")")" 2>/dev/null
    fi
  done < <(images "$tag")
  return "$bad"
}

# unwanted <image>...: the asked images that the SDK has already.
unwanted() {
  local spec api tag
  for spec in "$@"; do
    IFS=: read -r api tag _ <<<"$spec"
    [ ! -e "${ANDROID_HOME:?}/system-images/android-$api/$tag/x86_64" ] || echo "$api:$tag"
  done
}

main() {
  local bad=0 spec
  emu=${1:?emu} out=${2:?output dir}
  shift 2
  adb_bin=${ANDROID_HOME:?}/platform-tools/adb
  : "${ANDROID_AVD_HOME:?}"
  # shellcheck disable=SC2086 # Words.
  boards=$(boards ${ARMS:-}) || exit 2
  if [ "${GITHUB_ACTIONS:-}" != true ] && [ -n "$(unwanted "$@")" ]; then
    echo "$ANDROID_HOME has $(unwanted "$@" | xargs) already: use an SDK directory of its own, since images are deleted after their boots" >&2
    exit 2
  fi
  mkdir -p "$out"
  python3 -I -c 'import json, sys; print(json.dumps({"kind": "images", "host_cpu": sys.argv[1], "boards": sys.argv[2].split()}))' \
    "$(sed -n 's/^model name.*: //p' /proc/cpuinfo 2>/dev/null | head -1)" "$boards" >"$out/run.json"
  printf 'image\tshape\tboard\tboot ms\tdrawn\tcrashes\tkernel faults\tMiB\tnote\n' >"$out/boots.tsv"
  "$emu" -version | head -1
  for spec in "$@"; do
    echo "::group::$spec"
    try "$spec" || bad=1
    echo "::endgroup::"
  done
  exit "$bad"
}

# Seconds one adb command may take; boot() has its board's own.
patience=20
adb() { timeout "$patience" "$adb_bin" -s "emulator-$port" "$@"; }

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT
  main "$@"
fi
