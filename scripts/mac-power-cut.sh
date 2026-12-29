#!/usr/bin/env bash
# What a power cut leaves of an Android device on a Mac, without cutting this Mac's power (#3273):
#
#   scripts/mac-power-cut.sh <emu> <output dir> <system image dir> <auto|fsync|unsafe> <rounds> [KIND...]
#
# The AVDs are on an APFS volume of their own, in a disk image. The cut is a clone of the image's file, made in one
# moment: what macOS still held in memory isn't in it. emu gets SIGKILL, and the device starts from the clone, as after
# a restart of the Mac. The rounds take turns through the kinds (default: all):
#   first      a new device, cut 0 to 12 s into its first boot
#   completed  a new device, cut in the 4 s after its first boot is over
#   writes     a new device, cut after 5 to 25 s of synced writes in the session of its first boot
#   later      a device that was stopped in an orderly way, cut after 3 to 15 s of synced writes in its next session
#   clone      a device made from the image's golden, cut 0 to 5 s after it was made, before its first start
# After each cut the device must boot, hold every file it had reported as synced, keep a setting made before (later),
# have its packages and be writable. With `unsafe` it may not: that is the control, and shows the cut does lose data.
#
# What this can't show: the drive's own cache. Everything macOS handed to the drive counts as kept.
#
# Needs no root: 16 GB of address space, of which it fills about 6 (12 with `clone`), `timeout` (coreutils) and a free
# port pair (PORT, 5750). It asks the adb server everyone shares and never restarts it. Ends only what it started.
set -euo pipefail
[ "$(uname -s)" = Darwin ] || {
  echo "this is for a Mac; on Linux: scripts/ci/hard-kill.sh" >&2
  exit 1
}
emu=$(realpath "${1:?emu}") out=${2:?output dir} image=$(realpath "${3:?system image dir}") mode=${4:?auto, fsync or unsafe} rounds=${5:?rounds}
shift 5
kinds=("$@")
[ $# -gt 0 ] || kinds=(first completed writes later clone)
mkdir -p "$out"
out=$(realpath "$out")
port=${PORT:-5750} serial="emulator-${PORT:-5750}"
adb_bin=${ANDROID_HOME:-$HOME/Library/Android/sdk}/platform-tools/adb
work=$(realpath "$(mktemp -d "${TMPDIR:-/tmp}/power-cut.XXXXXX")")
export ANDROID_AVD_HOME=$work/disk/avd
state=$ANDROID_AVD_HOME/cut.avd/simee table=$out/table.md dev="" pid=""
session=$(sysctl -n kern.bootsessionuuid)
raw=(-imagekey diskimage-class=CRawDiskImage)

say() { echo "[$(date +%T)] $*" >&2; }
# Never fails: a guest that doesn't answer gives an empty answer, which the checks judge.
sh() { timeout "${2:-30}" "$adb_bin" -s "$serial" shell "$1" </dev/null 2>/dev/null | tr -d '\r' || true; }
between() { awk -v r=$RANDOM -v a="$1" -v b="$2" 'BEGIN { printf "%.1f", a + r / 32768 * (b - a) }'; }
attach() { dev=$(hdiutil attach -nobrowse -mountpoint "$work/disk" "${raw[@]}" "$work/disk.img" 2>/dev/null | awk 'NR == 1 { print $1 }') && [ -n "$dev" ]; }
detach() {
  # emu's files are closed a moment after it is gone.
  for _ in $(seq 1 50); do
    if hdiutil detach "$dev" >/dev/null 2>&1; then
      dev=""
      return 0
    fi
    sleep 0.1
  done
  hdiutil detach -force "$dev" >/dev/null 2>&1
  dev=""
}
# use IMAGE: goes on with a clone of that image.
use() {
  [ -z "$dev" ] || detach
  cp -c "$1" "$work/disk.img.new" && mv "$work/disk.img.new" "$work/disk.img"
  attach
}
kill_it() {
  [ -n "$pid" ] || return 0
  kill -KILL "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  pid=""
}
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  kill_it
  [ -z "$dev" ] || detach || true
  # Only when nothing is mounted there any more.
  if grep -qF "$work/disk" < <(mount); then echo "still mounted: $work/disk" >&2; else rm -rf "$work"; fi
}
trap cleanup EXIT
trap 'exit 130' INT TERM

start() {
  # There from the start: on a busy Mac what reads it can be faster than emu.
  : >"$1"
  "$emu" -avd cut -port "$port" -no-window -no-audio -no-boot-anim -disk-cache "$mode" -verbose >>"$1" 2>&1 </dev/null &
  pid=$!
}
# booted LOG LIMIT: waits for emu's own `boot completed` line; sets `took`.
booted() {
  local t0=$SECONDS
  while [ $((SECONDS - t0)) -lt "$2" ]; do
    # Anywhere in a line: the renderer's own output can end up in front of it.
    if grep -q 'emu: boot completed in' "$1"; then
      took="$(sed -nE 's/.*emu: boot completed in ([0-9.]+)s.*/\1/p' "$1" | head -1) s"
      timeout 30 "$adb_bin" -s "$serial" wait-for-device || true
      return 0
    fi
    kill -0 "$pid" 2>/dev/null || {
      took="emulator exited"
      return 1
    }
    # A guest whose file system is damaged panics and starts again, for ever.
    [ "$(grep -c 'vCPUs started (first guest entry)' "$1")" -lt 8 ] || {
      took="restarted over and over"
      return 1
    }
    sleep 0.2
  done
  took="no boot in $2 s"
  return 1
}
# must_boot LOG: a boot nothing was done to yet.
must_boot() {
  booted "$1" 240 || {
    tail -5 "$1" >&2
    echo "a device didn't boot before any cut: $took ($1)" >&2
    exit 1
  }
}
root() {
  timeout 20 "$adb_bin" -s "$serial" root >/dev/null 2>&1 || true
  sleep 2
  timeout 30 "$adb_bin" -s "$serial" wait-for-device || true
}
# messages FILE: what the guest's kernel says is wrong with its file systems, without the times.
messages() {
  sh 'dmesg | grep -iE "EXT4-fs (error|warning)|F2FS-fs.*(error|corrupt|inconsistent|invalid)|fs_mgr.*(fail|unable)"' |
    sed -E 's/^\[ *[0-9.]+\] *(\[ *T[0-9]+\] *)?//' | sort -u >"$1"
}
cut_power() {
  # What was reported by now: the disk goes on for a moment after the clone, and so does the guest.
  [ -z "$sums" ] || cp "$sums.raw" "$sums.cut"
  cp -c "$work/disk.img" "$work/cut.img"
  kill_it
  use "$work/cut.img"
  rm "$work/cut.img"
  # A Mac that restarted has another boot session: what emu wrote down about this one must not count as the same.
  grep -rlsF --include='*first-boot-host' --include=golden-clone "$session" "$state" | while read -r f; do
    printf 00000000-0000-0000-0000-000000000000 >"$f"
  done || true
}

truncate -s 16g "$work/disk.img"
mkdir "$work/disk"
blank=$(hdiutil attach -nomount "${raw[@]}" "$work/disk.img" 2>/dev/null | awk 'NR == 1 { print $1 }')
newfs_apfs -v simee-cut "$blank"
hdiutil detach "$blank" >/dev/null 2>&1
attach
mkdir "$ANDROID_AVD_HOME"
create=(-sysdir "$image" -cores 4 -memory 2048 -lcd 720x1280@320)
wants() { case " ${kinds[*]} " in *" $1 "*) return 0 ;; *) return 1 ;; esac; }
"$emu" -create-avd cut "${create[@]}" -no-golden >"$out/create.log" 2>&1
detach
cp -c "$work/disk.img" "$work/new.img"
say "a device that is never cut: what its kernel says anyway, and what \`later\` starts from"
use "$work/new.img"
for n in first second; do
  start "$out/uncut-$n.log"
  must_boot "$out/uncut-$n.log"
  root
  messages "$out/uncut-$n.txt"
  sh 'settings put global simee_cut kept'
  sleep 10
  sh sync
  kill -INT "$pid"
  wait "$pid" || true
  pid=""
done
sort -u "$out"/uncut-{first,second}.txt >"$out/uncut.txt"
detach
cp -c "$work/disk.img" "$work/used.img"
if wants clone; then
  say "the image's golden"
  use "$work/new.img"
  "$emu" -delete-avd cut >/dev/null 2>&1
  "$emu" -create-avd first "${create[@]}" -require-golden >"$out/golden.log" 2>&1
  "$emu" -delete-avd first >/dev/null 2>&1
  detach
  cp -c "$work/disk.img" "$work/golden.img"
fi

# shellcheck disable=SC2016 # the guest's shell expands it
write='mkdir -p /data/local/tmp/w; cd /data/local/tmp/w; i=0
while true; do i=$((i+1)); dd if=/dev/urandom of=f$i bs=16384 count=$((i % 64 + 1)) 2>/dev/null; fsync f$i; fsync .; echo "$(sha256sum f$i)"; done'
{
  echo "| Round | Kind | Cut | On the disk after it | Next start | Packages | Synced files kept | Result |"
  echo "|---|---|---|---|---|---|---|---|"
} | tee "$table"
bad=0 lost=0 total=0
for ((r = 1; r <= rounds; r++)); do
  kind=${kinds[(r - 1) % ${#kinds[@]}]} sums="" at="" log=$out/$r-before.log
  case $kind in
    clone)
      use "$work/golden.img"
      "$emu" -create-avd cut "${create[@]}" >"$log" 2>&1
      at=$(between 0 5)
      sleep "$at"
      when="$at s after it was made"
      ;;
    first)
      use "$work/new.img"
      start "$log"
      at=$(between 0.3 12)
      sleep "$at"
      when="$at s after the start"
      ;;
    completed)
      use "$work/new.img"
      start "$log"
      must_boot "$log"
      at=$(between 0 4)
      sleep "$at"
      when="$at s after boot completed"
      ;;
    writes | later)
      if [ "$kind" = later ]; then use "$work/used.img"; else use "$work/new.img"; fi
      start "$log"
      must_boot "$log"
      sums=$out/$r-sums
      timeout 120 "$adb_bin" -s "$serial" shell "$write" >"$sums.raw" 2>/dev/null </dev/null &
      writer=$!
      if [ "$kind" = later ]; then at=$(between 3 15); else at=$(between 5 25); fi
      sleep "$at"
      when="after $at s of synced writes"
      ;;
    *)
      echo "no such kind: $kind" >&2
      exit 1
      ;;
  esac
  cut_power
  [ -z "$sums" ] || {
    kill "$writer" 2>/dev/null || true
    wait "$writer" 2>/dev/null || true
  }
  if [ -e "$state/userdata.img" ]; then
    there="a device"
  elif [ -e "$state/.userdata.img.first-boot" ]; then
    there="an unfinished first boot"
  else
    there="no device yet"
  fi
  ls -lasR "$state" >"$out/$r-ls.txt" 2>&1 || true
  start "$out/$r-after.log"
  result=ok packages="" files=""
  if booted "$out/$r-after.log" 180; then
    next=$took
    ! grep -q 'was interrupted: starting it over' "$out/$r-after.log" || next="$next, started over"
    root
    packages=$(sh 'pm list packages | wc -l' | tr -d ' ')
    [ "$(sh 'echo x >/data/local/tmp/x && fsync /data/local/tmp/x && cat /data/local/tmp/x')" = x ] || result="/data can't be written"
    [ "${packages:-0}" -gt 50 ] || result="packages are missing"
    [ "$kind" != later ] || [ "$(sh 'settings get global simee_cut')" = kept ] || result="an older setting is gone"
    messages "$out/$r-messages.txt"
    new=$(comm -23 "$out/$r-messages.txt" "$out/uncut.txt" | head -1 | tr '|' '/' | cut -c1-160)
    [ -z "$new" ] || result="its kernel says: $new"
    if [ -n "$sums" ]; then
      # Whole lines only: the last one may be cut.
      tr -d '\r' <"$sums.cut" | grep -E '^[0-9a-f]{64}  f[0-9]+$' | sort >"$sums" || true
      sh 'cd /data/local/tmp/w && sha256sum f*' 120 | sort >"$sums.found"
      n=$(wc -l <"$sums" | tr -d ' ')
      kept=$(comm -12 "$sums" "$sums.found" | wc -l | tr -d ' ')
      files="$kept of $n" lost=$((lost + n - kept)) total=$((total + n))
      [ "$n" -gt 0 ] || result="$result; no file was reported, so nothing was tested"
      [ "$kept" = "$n" ] || result="lost files that were synced"
    fi
  else
    next=$took result="didn't boot"
    cp "$state/console.log" "$out/$r-console.log" 2>/dev/null || true
    why=$(grep -aoE '(EXT4|F2FS)-fs error .*' "$out/$r-console.log" 2>/dev/null | head -1 | tr -d '\r' | tr '|' '/' | cut -c1-160 || true)
    [ -z "$why" ] || result="damaged: $why"
  fi
  kill_it
  if [ "$result" != ok ]; then
    bad=$((bad + 1))
    # KEEP=1: the disk as it is now, after the start that went wrong.
    [ -z "${KEEP:-}" ] || cp -c "$work/disk.img" "$out/$r-disk.img" || true
  fi
  echo "| $r | $kind | $when | $there | $next | $packages | $files | $result |" | tee -a "$table"
done
{
  echo
  echo "$mode: $rounds cuts, $bad went wrong; $lost of $total synced files lost."
} | tee -a "$table"
[ "$mode" = unsafe ] || [ "$bad" = 0 ]
