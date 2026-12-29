#!/usr/bin/env bash
# What a line of the guest's log costs on its way through /dev/hvc1, with the terminal as Android leaves it and raw (#2720):
#   scripts/ci/log-cost.sh <emu> <image directory> <output dir>
set -euo pipefail
emu=$1 image=$2 out=$3
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/post-boot-avd
mkdir -p "$ANDROID_AVD_HOME"
adb="$ANDROID_HOME/platform-tools/adb -s emulator-5554"
"$emu" -create-avd dev -sysdir "$image" -cores 4 -memory 2048 -lcd 720x1280@320 >"$out/create.log" 2>&1
setsid "$emu" -avd dev -port 5554 -no-window -no-audio -no-boot-anim -accel on -verbose -logcat '*:I' -logcat-output "$out/logcat.txt" >"$out/boot.log" 2>&1 </dev/null &
pid=$!
until grep -q '^emu: boot completed' "$out/boot.log"; do
  kill -0 $pid
  sleep 0.2
done
sleep 45
$adb root || true
sleep 3
$adb wait-for-device
{
  $adb shell 'ls -lZ /dev/hvc* /dev/vport*; for p in /sys/class/virtio-ports/*; do echo "$p $(cat $p/name 2>/dev/null)"; done; getprop | grep vport; grep -rn "vport\|hvc" /vendor/etc/ueventd.rc /vendor/ueventd.rc /system/etc/ueventd.rc /vendor/etc/selinux/vendor_file_contexts /system/etc/selinux/plat_file_contexts; ps -AZ | grep -E "logcat|qemu|ranchu"'
  $adb shell cat /vendor/etc/init/hw/init.ranchu.rc
} >"$out/guest.txt" 2>&1 || true
$adb pull /sys/fs/selinux/policy "$out/policy" || true
sesearch -A -s logpersist -c chr_file "$out/policy" >"$out/logpersist.txt" 2>&1 || true
python3 -I - "$out" <<'P'
import sys
line = "a line of about the usual length, with nothing that needs escaping, as an app writes it %05d\n"
open(sys.argv[1] + "/lines.txt", "w").write("".join(line % i for i in range(5000)))
P
$adb push "$out/lines.txt" /data/local/tmp/lines.txt
python3 -I - "$out" <<'P'
import sys
# A stack trace as Android logs it: one entry, its lines after a tab.
trace = "java.lang.IllegalStateException: a failure as an app logs it\n" + "".join("\tat com.example.app.Some.method(Some.java:%d)\n" % i for i in range(18))
open(sys.argv[1] + "/trace.txt", "w").write(trace)
P
$adb push "$out/trace.txt" /data/local/tmp/trace.txt
cat >"$out/burst.sh" <<'P'
lc=$(pidof logcat | tr ' ' '\n' | head -1)
s() { awk '{print $14+$15}' /proc/$lc/stat; }
a=$(s)
if [ "$1" = lines ]; then
  for i in 1 2 3 4; do logwrapper cat /data/local/tmp/lines.txt; done
else
  t=$(cat /data/local/tmp/trace.txt)
  i=0
  while [ $i -lt 1000 ]; do log -t trace "$t"; i=$((i + 1)); done
fi
sleep 2
b=$(s)
echo "$lc $((b - a))"
P
$adb push "$out/burst.sh" /data/local/tmp/burst.sh
ticks() { awk '{print $14+$15}' "/proc/$pid/stat"; }
for r in 1 2 3 4 5 6; do
  modes='opost -opost'
  [ $((r % 2)) = 0 ] && modes='-opost opost'
  for m in $modes; do
    $adb shell "stty -F /dev/hvc1 $m" || true
    for what in lines traces; do
      sleep 1
      a=$(ticks)
      g=$($adb shell "sh /data/local/tmp/burst.sh $what" | tr -d '\r' | tail -1)
      b=$(ticks)
      echo "$r $m $what logcat pid and ticks: $g emu ticks: $((b - a))"
    done
  done
done | tee "$out/cost.txt"
tail -c 3000 "$out/logcat.txt" | tail -8 | cat -A | cut -c1-200 >"$out/tail.txt"
kill -INT $pid
wait $pid || true
cat "$out/guest.txt" "$out/logpersist.txt"
