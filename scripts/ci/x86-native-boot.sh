#!/usr/bin/env bash
# Boots an API 36 x86_64 AVD on simee's own x86 board on KVM (`EMU_X86_BOARD=native`, #4804), with no
# QEMU, and checks from inside the guest what the board gave it (#4799, #4800). The board has no
# graphics yet, so Android stops short of `sys.boot_completed`; adbd is up long before that.
#
#   scripts/ci/x86-native-boot.sh <emu> <adb> <avd> <image dir> <output dir>
#
# 1. A boot with the kernel's log on the console, to Android's second-stage init and an adb shell:
#    the disks, the devices and their slots, the input order, the network, the battery, and 32 MiB
#    written and synced. Then emu is killed with SIGKILL, as a crash would.
# 2. A quiet boot on the same disks: the file reads back whole, and emu stops in order on SIGINT.
# 3. The system and vendor images hold the bytes they had before.
set -euo pipefail
emu=${1:?emu} adb_bin=${2:?adb} avd=${3:?avd} image=${4:?image dir} out=${5:?output dir}
mkdir -p "$out"
export EMU_X86_BOARD=native
port=5554
adb() { timeout 20 "$adb_bin" -s "emulator-$port" "$@"; }
fail() {
  echo "::error::$1"
  exit 1
}

pid=
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT

# boot <log> <emu args...>: starts emu and waits for a shell in the guest. Sets `pid` and `ms`.
boot() {
  local log=$1 start
  shift
  start=$(date +%s%3N)
  "$emu" -avd "$avd" -port "$port" -no-renderer -no-audio -verbose "$@" >"$log" 2>&1 &
  pid=$!
  for _ in $(seq 1 600); do
    kill -0 "$pid" 2>/dev/null || fail "emu exited before adb answered"
    if [ "$(adb shell echo up 2>/dev/null | tr -d '\r')" = up ]; then
      ms=$(($(date +%s%3N) - start))
      return
    fi
    sleep 0.2
  done
  fail "no adb shell within the time limit"
}

images() { sha256sum "$image/system.img" "$image/vendor.img"; }
images >"$out/images.before"
"$adb_bin" start-server

echo "::group::First boot, the kernel's log on the console"
boot "$out/boot1.log" -show-kernel
echo "adb shell after $ms ms"
grep -F "on simee's own x86 board" "$out/boot1.log" || fail "the log doesn't name the board"
if pgrep -f qemu-system; then fail "a QEMU is running"; fi
adb shell 'ls -l /sys/block | sed -n "s/.*\(vd[a-z]\) -> .*0000:00:\([0-9a-f.]*\).*/\1 \2/p"' | tr -d '\r' | tee "$out/pci.txt"
for want in "vda 03.0" "vdb 04.0" "vdc 05.0" "vdd 06.0" "vde 07.0"; do
  grep -qxF "$want" "$out/pci.txt" || fail "no disk at '$want'"
done
adb shell 'getevent -pl 2>/dev/null | grep -E "add device|name:"' | tr -d '\r' | tee "$out/input.txt"
# By event number, the order the kernel found them in: getevent lists them as its directory read returns them, any way round.
names=$(awk '/add device/ { event = $NF; sub(/.*event/, "", event) } /name:/ { split($0, part, "\""); print event, part[2] }' "$out/input.txt" |
  sort -n | cut -d' ' -f2- | grep -E 'virtio|qwerty' | xargs)
[ "$names" = "virtio_input_multi_touch_1 qwerty2 virtio_input_rotary" ] || fail "the input devices are: $names"
# Android's radio service gives eth0 its address, and it doesn't get that far without graphics: root
# does it here, with a rule past netd's, which know no network yet. At priority 0: without graphics Android
# restarts netd every few seconds, and each start deletes every rule but those (RouteController's flushRules),
# so one at priority 1 could go between two pings: "Network is unreachable".
adb root >/dev/null || true
for _ in $(seq 1 50); do
  [ "$(adb shell id -u 2>/dev/null | tr -d '\r')" != 0 ] || break
  sleep 0.2
done
adb shell 'ip link set eth0 up; ip addr add 10.0.2.15/24 dev eth0; ip rule add pref 0 lookup main; ip -o addr
  ping -c 3 -W 2 10.0.2.2' 2>&1 | tr -d '\r' | tee "$out/net.txt" || true
grep -q ' 0% packet loss' "$out/net.txt" || fail "the guest can't reach the host over eth0"
adb emu power capacity 37 >/dev/null
battery=
for _ in $(seq 1 50); do
  battery=$(adb shell 'cat /sys/class/power_supply/battery/capacity /sys/class/power_supply/ac/online' 2>/dev/null | tr -d '\r' | xargs)
  [ "$battery" != "37 1" ] || break
  sleep 0.2
done
[ "$battery" = "37 1" ] || fail "the console set the battery to 37% on AC, and the guest reads '$battery'"
echo "the guest's battery follows the console: 37%, on AC"
sum=$(adb shell 'cd /data/local/tmp && dd if=/dev/urandom of=synced bs=1048576 count=32 2>/dev/null && fsync synced && sha256sum synced' | cut -d' ' -f1)
[ "${#sum}" = 64 ] || fail "couldn't write and sync a file on /data"
kill -KILL "$pid"
wait "$pid" 2>/dev/null || true
pid=
cp "${ANDROID_AVD_HOME:?}/$avd.avd/simee/console.log" "$out/console1.log"
bash scripts/x86-boot-stage.sh "$out/console1.log" | tee "$out/stages.txt"
grep -Eq 'Android second-stage init +reached' "$out/stages.txt" || fail "no second-stage init on the console"
echo "::endgroup::"

echo "::group::Second boot, after the kill"
boot "$out/boot2.log"
echo "adb shell after $ms ms"
echo "$ms" >"$out/adb-ms.txt"
[ "$(adb shell sha256sum /data/local/tmp/synced | cut -d' ' -f1)" = "$sum" ] || fail "a synced file didn't survive emu being killed"
echo "32 MiB synced before the kill read back whole"
start=$(date +%s%3N)
kill -INT "$pid"
rc=0
wait "$pid" || rc=$?
pid=
echo "stopped in $(($(date +%s%3N) - start)) ms, exit $rc"
[ "$rc" = 130 ] || fail "emu exited $rc on SIGINT, not 130"
grep -E 'vCPUs started|stopped after|vcpu[0-9]+:' "$out/boot2.log" | tee "$out/exits.txt"
echo "::endgroup::"

images >"$out/images.after"
cmp "$out/images.before" "$out/images.after" || fail "a boot wrote to the SDK's images"
echo "the system and vendor images are unchanged"
