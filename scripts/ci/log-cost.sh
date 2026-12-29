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
  $adb shell 'id; uname -r; getprop ro.boot.logcat; ps -AZ | grep -w logcat; grep -rn -A8 goldfish-logcat /vendor/etc/init/ /system/etc/init/; ls -lZ /dev/hvc1; which strace stty logwrapper; stty -a -F /dev/hvc1 </dev/hvc1; grep -c . /proc/tty/drivers; cat /proc/tty/drivers'
} >"$out/guest.txt" 2>&1 || true
python3 -I - "$out" <<'P'
import sys
line = "a line of about the usual length, with nothing that needs escaping, as an app writes it %05d\n"
open(sys.argv[1] + "/lines.txt", "w").write("".join(line % i for i in range(5000)))
P
$adb push "$out/lines.txt" /data/local/tmp/lines.txt
lc=$($adb shell pidof logcat | tr -d '\r' | awk '{print $1}')
$adb shell "timeout 6 strace -f -p $lc -e trace=write,writev -s 200 -o /data/local/tmp/st.txt & sleep 1; logwrapper head -n 30 /data/local/tmp/lines.txt; log -t multi \"\$(head -n 12 /data/local/tmp/lines.txt)\"; wait; tail -60 /data/local/tmp/st.txt" >"$out/strace.txt" 2>&1 || true
for r in 1 2 3 4 5 6; do
  modes='opost -opost'
  [ $((r % 2)) = 0 ] && modes='-opost opost'
  for m in $modes; do
    $adb shell "stty -F /dev/hvc1 $m" || true
    sleep 1
    h=$(awk '{print $14, $15}' /proc/$pid/stat)
    g=$($adb shell "s() { awk '{print \$14+\$15}' /proc/$lc/stat; }; a=\$(s); t=\$(date +%s%N); i=0; while [ \$i -lt 4 ]; do logwrapper cat /data/local/tmp/lines.txt; i=\$((i+1)); done; sleep 2; echo \$a \$(s) \$(( (\$(date +%s%N) - t) / 1000000 ))" | tr -d '\r')
    echo "$r $m guest(before after ms): $g host(user sys before, after): $h $(awk '{print $14, $15}' /proc/$pid/stat) lines $(cat "$out"/logcat.txt* | grep -c 'a line of about' || true)"
  done
done | tee "$out/cost.txt"
tail -c 3000 "$out/logcat.txt" | tail -8 | cat -A | cut -c1-200 >"$out/tail.txt"
kill -INT $pid
wait $pid || true
cat "$out/guest.txt" "$out/strace.txt"
