#!/usr/bin/env bash
# What a host's power cut leaves of an Android device that has been busy for minutes (#3273):
#
#   scripts/ci/disk-cut.sh <emu> <stock emulator> <output dir> <unsafe|fsync|stock> <minutes to spend>
#
# hard-kill.sh (#5618) cuts seconds after the writes begin, before Linux writes anything back by itself (after 5 to
# 30 s). Here the guest writes for 1 to 4 minutes, so part of it has reached the disk, in the host's order and not
# the guest's. Every round starts from the same device. The cut: the image goes on from what had reached the disk.
set -euo pipefail
emu=$(realpath "$1") stock=$2 out=$3 arm=$4 minutes=$5
mkdir -p "$out"
out=$(realpath "$out")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb serial=emulator-5554
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/cut.XXXXXX")
export ANDROID_AVD_HOME=$work/disk/avd
table=$out/table.md loop="" pid=""
sh() { timeout "${2:-30}" "$adb_bin" -s "$serial" shell "$1" </dev/null 2>/dev/null | tr -d '\r'; }
attach() {
  loop=$(sudo losetup --find --show --direct-io=on "$work/disk.img")
  echo "0 $(sudo blockdev --getsz "$loop") linear $loop 0" | sudo dmsetup create simee-cut
  sudo mount /dev/mapper/simee-cut "$work/disk"
}
detach() {
  for _ in $(seq 1 100); do
    ! sudo umount "$work/disk" 2>/dev/null || break
    sleep 0.1
  done
  sudo dmsetup remove --retry simee-cut
  sudo losetup -d "$loop"
  loop=""
}
kill_it() {
  [ -z "$pid" ] || kill -KILL -- "-$pid" 2>/dev/null || true
  pid=""
  sleep 2
}
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  kill_it
  [ -z "$loop" ] || {
    sudo umount -l "$work/disk" || true
    sudo dmsetup remove --retry simee-cut || true
    sudo losetup -d "$loop" || true
  }
}
trap cleanup EXIT
# start LOG: the emulator in a process group of its own.
start() {
  if [ "$arm" = stock ]; then
    setsid "$stock" -avd cut -port 5554 -no-window -no-audio -no-boot-anim -no-snapshot -accel on -gpu swiftshader_indirect -verbose >"$1" 2>&1 </dev/null &
  else
    SIMEE_DISK_CACHE=$arm setsid "$emu" -avd cut -port 5554 -no-window -no-audio -no-boot-anim -accel on -verbose >"$1" 2>&1 </dev/null &
  fi
  pid=$!
}
# booted LIMIT: waits for sys.boot_completed; sets `took`.
booted() {
  local t0=$SECONDS
  while [ $((SECONDS - t0)) -lt "$1" ]; do
    kill -0 "$pid" 2>/dev/null || {
      took="emulator exited"
      return 1
    }
    [ "$(sh 'getprop sys.boot_completed' 5)" != 1 ] || {
      took=$((SECONDS - t0))
      return 0
    }
    sleep 1
  done
  took="no boot in $1 s"
  return 1
}
root() {
  "$adb_bin" -s "$serial" root >/dev/null 2>&1 || true
  for _ in $(seq 1 30); do
    [ "$(sh 'id -u' 5)" != 0 ] || return 0
    sleep 1
  done
  echo "::warning::no adb root"
}
stop() {
  sh 'sync; reboot -p' 20 || true
  for _ in $(seq 1 60); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 1
  done
  ! kill -0 "$pid" 2>/dev/null || timeout 20 "$adb_bin" -s "$serial" emu kill >/dev/null 2>&1 || true
  for _ in $(seq 1 60); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 1
  done
  kill_it
}

mkdir "$work/disk"
truncate -s 24G "$work/disk.img"
mkfs.ext4 -q "$work/disk.img"
attach
sudo chown "$(id -u):$(id -g)" "$work/disk"
mkdir "$ANDROID_AVD_HOME"
"$emu" -create-avd cut -sysdir "$ANDROID_HOME/system-images/android-36/default/x86_64" -no-golden -cores 4 -memory 2048 -lcd 720x1280@320
start "$out/first.log"
booted 420 || {
  tail -30 "$out/first.log"
  echo "::error::first boot: $took"
  exit 1
}
sleep 45
sh 'settings put global simee_hard kept'
sleep 15
stop
start "$out/second.log"
booted 240
for p in $(pgrep -g "$pid"); do
  tr '\0' ' ' <"/proc/$p/cmdline"
  echo
done >"$out/argv.txt"
grep -oE '[^ ]*(cache=)[^ ]*' "$out/argv.txt" | sort -u | head || true
root
sh 'grep -E " /data | /metadata " /proc/mounts; getprop ro.crypto.state; getprop ro.crypto.type' | tee "$out/mounts.txt"
[ "$(sh 'settings get global simee_hard')" = kept ] || {
  echo "::error::the setting wasn't kept by an orderly stop"
  exit 1
}
stop
sync
detach
cp --sparse=always "$work/disk.img" "$work/good.img"
attach
df -h "$work" | tail -1

# Files written with fsync and then reported, a package's code compiled again, and settings changed each second.
# shellcheck disable=SC2016 # the guest's shell expands it
write='mkdir -p /data/local/tmp/w; cd /data/local/tmp/w; i=0
(while true; do cmd package compile -f -m speed com.android.settings >/dev/null 2>&1; cmd package compile -f -m verify com.android.settings >/dev/null 2>&1; done) &
(n=0; while true; do n=$((n+1)); settings put global simee_n $n; sleep 1; done) &
while true; do
  i=$((i+1)); dd if=/dev/urandom of=f$i bs=16384 count=$((i % 64 + 1)) 2>/dev/null; fsync f$i; fsync .
  echo "$(date +%s) $(sha256sum f$i)"; [ $((i % 5)) != 0 ] || unlink f$((i - 3)); sleep 0.1
done'
{
  echo "| Round | Busy for | Boot after the cut | Synced files: kept, gone, damaged | Newest kept file is older than the cut by | File system errors | Result |"
  echo "|---|---|---|---|---|---|---|"
} | tee "$table"
rounds=0 dead=0 wiped=0 errs=0 gone=0 broken=0 total=0
until=$((SECONDS + minutes * 60))
while [ "$SECONDS" -lt "$until" ]; do
  r=$((rounds + 1))
  start "$out/busy-$r.log"
  booted 240 || {
    echo "::error::round $r: the good device didn't boot: $took"
    tail -20 "$out/busy-$r.log"
    exit 1
  }
  root
  busy=$((RANDOM % 181 + 60))
  timeout 600 "$adb_bin" -s "$serial" shell "$write" >"$out/sums-$r.raw" 2>/dev/null </dev/null &
  writer=$!
  sleep "$busy"
  cut=$(date +%s)
  # What was reported by now: the disk goes on for a moment after the copy, and so does the guest.
  cp "$out/sums-$r.raw" "$out/sums-$r.cut"
  sudo dmsetup suspend --nolockfs --noflush simee-cut
  grep -E '^(Dirty|Writeback):' /proc/meminfo | tr -s ' ' | tr '\n' ' ' >"$out/dirty-$r.txt"
  cp --sparse=always "$work/disk.img" "$work/cut.img"
  sudo dmsetup resume simee-cut
  kill_it
  wait "$writer" || true
  detach
  mv "$work/cut.img" "$work/disk.img"
  attach
  tr -d '\r' <"$out/sums-$r.cut" | grep -E '^[0-9]+ [0-9a-f]{64}  f[0-9]+$' >"$out/sums-$r" || true
  start "$out/after-$r.log"
  result=ok files="" age="" fserr=""
  if booted 180; then
    boot="$took s"
    root
    sleep 5
    [ "$(sh 'settings get global simee_hard')" = kept ] || {
      result="wiped or settings lost"
      wiped=$((wiped + 1))
    }
    [ "$(sh 'echo x >/data/local/tmp/x && fsync /data/local/tmp/x && cat /data/local/tmp/x')" = x ] || result="/data can't be written"
    sh 'cd /data/local/tmp/w && sha256sum f*' 180 >"$out/found-$r" || true
    read -r k g b t newest < <(
      python3 -I - "$out/sums-$r" "$out/found-$r" <<'P'
import re, sys
want = {}
for line in open(sys.argv[1]):
    at, digest, name = line.split()
    want[name] = (int(at), digest)
# Those the writer removed again: every fifth, three back.
last = max((int(n[1:]) for n in want), default=0)
for i in range(5, last + 2, 5):
    want.pop(f"f{i - 3}", None)
found = {n: d for d, n in re.findall(r"^([0-9a-f]{64})  (f\d+)$", open(sys.argv[2]).read(), re.M)}
kept = [n for n, (_, d) in want.items() if found.get(n) == d]
bad = [n for n, (_, d) in want.items() if n in found and found[n] != d]
print(len(kept), len(want) - len(kept) - len(bad), len(bad), len(want), max((want[n][0] for n in kept), default=0))
P
    )
    files="$k, $g, $b of $t"
    [ "$newest" = 0 ] || age="$((cut - newest)) s"
    gone=$((gone + g)) broken=$((broken + b)) total=$((total + t))
  else
    boot="$took" result="didn't boot"
    dead=$((dead + 1))
  fi
  sh 'dmesg' 30 >"$out/dmesg-$r.txt" || true
  sh 'logcat -d -b all | grep -iE "fsck|fs_mgr|ext4|f2fs|corrupt|vold" | head -300' 60 >"$out/logcat-$r.txt" || true
  cp "$ANDROID_AVD_HOME/cut.avd/simee/console.log" "$out/console-$r.log" 2>/dev/null || true
  fserr=$(cat "$out/dmesg-$r.txt" "$out/console-$r.log" "$out/after-$r.log" 2>/dev/null |
    grep -aciE 'EXT4-fs (error|warning)|F2FS-fs.*(error|corrupt|inconsisten|invalid)|bad geometry|checksum (error|failed|invalid)|Failed to mount|fs_mgr.*(fail|unable)' || true)
  [ "$fserr" = 0 ] || errs=$((errs + 1))
  echo "| $r | $busy s | $boot | $files | $age | $fserr | $result |" | tee -a "$table"
  kill_it
  detach
  cp --sparse=always --remove-destination "$work/good.img" "$work/disk.img"
  attach
  rounds=$r
done
{
  echo
  echo "$arm: $rounds cuts; $dead didn't boot, $wiped lost the first boot's setting, $errs had file system errors; of $total synced files $gone gone and $broken damaged."
} | tee -a "$table"
