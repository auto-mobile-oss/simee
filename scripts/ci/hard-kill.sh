#!/usr/bin/env bash
# Ends an x86_64 Android device the hard way while the guest writes, many times, and boots it again (#5618):
#
#   scripts/ci/hard-kill.sh <simee> <output dir> <kill|power> <auto|fsync|unsafe> <rounds>
#
# Linux with KVM, root through sudo. `kill`: emu gets SIGKILL. `power`: the host is gone too, with all it
# held in memory: the round goes on from a copy of what had reached the disk at that moment, as after a
# power cut or a cloud machine that is taken away. The second word is emu's `-disk-cache`.
#
# Every third round ends the device while it boots, the others while an app's worth of files is written,
# each with fsync and then reported. After each, the device must boot within simee's default time, be the
# same device (not wiped) and be writable. After a `kill`, and after a `power` without `unsafe`, every reported
# file must be whole. With `unsafe` a power cut may lose them or damage the device; the table counts both. A
# device counts as damaged only when its kernel says its file system is; any other that doesn't boot fails.
set -euo pipefail
simee=$(realpath "${1:?simee}") out=${2:?output dir} how=${3:?kill or power} cache=${4:?auto, fsync or unsafe} rounds=${5:?rounds}
mkdir -p "$out"
out=$(realpath "$out")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/hard.XXXXXX")
export SIMEE_STATE_DIR=$work/state ANDROID_AVD_HOME=$work/disk/avd
table=$out/table.md failed=0 loop="" serial=""

now() { date +%s%3N; }
secs() { python3 -I -c 'import sys; print(f"{int(sys.argv[1]) / 1000:.1f}")' "$1"; }
pid_of() { pgrep -o -f -- "/emu -avd hard " || true; }
sh() { timeout "${2:-30}" "$adb_bin" -s "$serial" shell "$1" </dev/null | tr -d '\r'; }

attach() {
  loop=$(sudo losetup --find --show --direct-io=on "$work/disk.img")
  echo "0 $(sudo blockdev --getsz "$loop") linear $loop 0" | sudo dmsetup create simee-hard
  sudo mount /dev/mapper/simee-hard "$work/disk"
}
detach() {
  # emu's files are closed a moment after it is gone.
  for _ in $(seq 1 100); do
    ! sudo umount "$work/disk" 2>/dev/null || break
    sleep 0.1
  done
  sudo dmsetup remove --retry simee-hard
  sudo losetup -d "$loop"
  loop=""
}
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  local p
  p=$(pid_of)
  [ -z "$p" ] || kill -KILL "$p" 2>/dev/null || true
  sleep 1
  [ -z "$loop" ] || {
    sudo umount -l "$work/disk" || true
    sudo dmsetup remove --retry simee-hard || true
    sudo losetup -d "$loop" || true
  }
}
trap cleanup EXIT

export SIMEE_DISK_CACHE=$cache

mkdir "$work/disk"
truncate -s 24G "$work/disk.img"
mkfs.ext4 -q "$work/disk.img"
attach
sudo chown "$(id -u):$(id -g)" "$work/disk"
mkdir "$ANDROID_AVD_HOME"
"$simee" create hard --platform android --system-image 36 --ram-mb 2048

# What the adb server and the kernel hold when a device doesn't come up, and whether adb finds it when told to.
adb_side() {
  {
    "$adb_bin" devices -l
    ss -tanp | grep -E ':(5037|555[0-9])' || true
    timeout 10 "$adb_bin" -s emulator-5554 shell getprop sys.boot_completed 2>&1 || true
    timeout 10 "$adb_bin" reconnect offline 2>&1 || true
    sleep 5
    echo "after 'adb reconnect offline':"
    "$adb_bin" devices -l
  } >"$out/$1.adb.txt" </dev/null
  cat "$out/$1.adb.txt"
  cp "/tmp/adb.$(id -u).log" "$out/adb-server.log" || true
}
# boot LOG: sets `ms` and `serial`; fails when the device doesn't come up.
boot() {
  local start
  start=$(now)
  # Only the first boot sets the device up; the others take seconds.
  local limit=60
  [ "$1" != first ] || limit=300
  "$simee" boot hard --timeout "$limit" >"$out/$1.log" 2>&1 </dev/null || {
    cat "$out/$1.log"
    adb_side "$1"
    cp "$ANDROID_AVD_HOME/hard.avd/simee/emu.log" "$out/$1.emu.log" || true
    cp "$ANDROID_AVD_HOME/hard.avd/simee/console.log" "$out/$1.console.log" || true
    return 1
  }
  ms=$(($(now) - start))
  serial=$(sed -n 's/^emu: hard on \(emulator-[0-9]*\) .*/\1/p' "$ANDROID_AVD_HOME/hard.avd/simee/emu.log" | tail -1)
}
# damage CONSOLE: what the guest's kernel said is wrong with its file system, if it did.
damage() {
  grep -aoE 'EXT4-fs error .*' "$1" 2>/dev/null | head -1 | tr -d '\r' | tr '|' '/' | cut -c1-200 || true
}
end_it() {
  local p
  p=$(pid_of)
  if [ "$how" = power ]; then
    # Nothing more reaches the disk from here on: neither the host's cache nor the file system is flushed.
    sudo dmsetup suspend --nolockfs --noflush simee-hard
    cp --sparse=always "$work/disk.img" "$work/cut.img"
    sudo dmsetup resume simee-hard
  fi
  [ -z "$p" ] || kill -KILL "$p"
  while [ -n "$(pid_of)" ]; do sleep 0.1; done
  if [ "$how" = power ]; then
    detach
    mv "$work/cut.img" "$work/disk.img"
    attach
  fi
}

keep_good() {
  sync
  sudo dmsetup suspend simee-hard
  cp --sparse=always "$work/disk.img" "$work/good.img"
  sudo dmsetup resume simee-hard
}

stop() {
  timeout 120 "$simee" shutdown hard >/dev/null
  while [ -n "$(pid_of)" ]; do sleep 0.1; done
}

boot first
# What a wiped device wouldn't have. Android writes settings out a moment after they are put.
sh 'settings put global simee_hard kept'
sleep 10
sh sync
stop
boot second
[ "$(sh 'settings get global simee_hard')" = kept ] || {
  echo "::error::the setting this test looks for wasn't kept by an orderly stop"
  exit 1
}

# What `simee shutdown` itself loses when the guest hasn't synced: reported, no failure.
{
  echo "| Written, then \`simee shutdown\` | Still there |"
  echo "|---|---|"
} | tee "$table"
for wait_s in 0 2 10; do
  # shellcheck disable=SC2016 # the guest's shell expands it
  sh 'settings put global simee_n '"s$wait_s"'; echo '"s$wait_s"' >/data/local/tmp/unsynced; echo'
  sleep "$wait_s"
  stop
  boot "unsynced-$wait_s"
  setting=no file=no
  [ "$(sh 'settings get global simee_n')" != "s$wait_s" ] || setting=yes
  [ "$(sh 'cat /data/local/tmp/unsynced')" != "s$wait_s" ] || file=yes
  echo "| $wait_s s before | setting: $setting, file: $file |" | tee -a "$table"
done
stop

# shellcheck disable=SC2016 # the guest's shell expands it
write='rm -rf /data/local/tmp/w; mkdir /data/local/tmp/w; cd /data/local/tmp/w; i=0
while true; do
  i=$((i+1)); dd if=/dev/urandom of=f$i bs=65536 count=$((i % 32 + 1)) 2>/dev/null; fsync f$i; fsync .
  echo "$(sha256sum f$i)"; settings put global simee_n $i &
done'
{
  echo
  echo "| Round | Ended | Boot after it | Reported files whole | Result |"
  echo "|---|---|---|---|---|"
} | tee -a "$table"
bad=0 lost=0 total=0 damaged=0
keep_good
for ((r = 1; r <= rounds; r++)); do
  : >"$out/sums-$r"
  wait_ms=$((RANDOM % 5000 + 500))
  if [ $((r % 3)) = 0 ]; then
    when="$(secs "$wait_ms") s into its boot"
    "$simee" boot hard >"$out/cut-$r.log" 2>&1 </dev/null &
    sleep "$(secs "$wait_ms")"
    end_it
    wait || true
  else
    when="$(secs "$wait_ms") s into its writes"
    boot "write-$r" || {
      echo "::error::round $r: the device didn't boot before anything was done to it"
      exit 1
    }
    timeout 300 "$adb_bin" -s "$serial" shell "$write" >"$out/sums-$r.raw" 2>/dev/null </dev/null &
    sleep "$(secs "$wait_ms")"
    end_it
    wait || true
    # Whole lines only: the last one may be cut.
    tr -d '\r' <"$out/sums-$r.raw" | grep -E '^[0-9a-f]{64}  f[0-9]+$' >"$out/sums-$r" || true
  fi
  result=ok whole="" took=""
  if boot "after-$r"; then
    took="$(secs "$ms") s"
    [ "$(sh 'settings get global simee_hard')" = kept ] || result="wiped: a setting of the first boot is gone"
    [ "$(sh 'echo x > /data/local/tmp/x && fsync /data/local/tmp/x && cat /data/local/tmp/x')" = x ] || result="/data can't be written"
    n=$(wc -l <"$out/sums-$r")
    if [ "$n" -gt 0 ]; then
      sh 'cd /data/local/tmp/w && sha256sum f*' 120 >"$out/found-$r" 2>/dev/null || true
      ok=$(sort "$out/found-$r" | comm -12 - <(sort "$out/sums-$r") | wc -l)
      whole="$ok of $n"
      total=$((total + n)) lost=$((lost + n - ok))
      if [ "$ok" -lt "$n" ] && [ "$how-$cache" != power-unsafe ]; then result="lost a file that was synced"; fi
    fi
    timeout 120 "$simee" shutdown hard >/dev/null 2>&1 || result="didn't shut down"
    while [ -n "$(pid_of)" ]; do sleep 0.1; done
  else
    result="didn't boot"
    if [ "$how-$cache" = power-unsafe ]; then
      why=$(damage "$out/after-$r.console.log")
      [ -z "$why" ] || result="damaged: $why" damaged=$((damaged + 1))
    fi
  fi
  echo "| $r | $when | $took | $whole | $result |" | tee -a "$table"
  sync
  if [ "$result" != ok ]; then
    bad=$((bad + 1))
    [[ "$result" == damaged:* ]] || failed=1
    # Go on from the last device that was well.
    p=$(pid_of)
    [ -z "$p" ] || kill -KILL "$p"
    while [ -n "$(pid_of)" ]; do sleep 0.1; done
    detach
    cp --sparse=always "$work/good.img" "$work/disk.img"
    attach
  else
    keep_good
  fi
done
{
  echo
  echo "$how, -disk-cache $cache: $((rounds - bad)) of $rounds rounds came back well, $damaged damaged; $lost of $total synced files lost."
} | tee -a "$table"
exit "$failed"
