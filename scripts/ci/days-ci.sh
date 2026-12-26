#!/usr/bin/env bash
# days-ci.sh <emu> <adb> <avd> <runs> <out>: each run boots the AVD, steps its clock by an hour and by five days with
# Android's framework running, and says whether the framework or the device restarted in the minute and a half after.
set -uo pipefail
emu=$1 adb_bin=$2 avd=$3 runs=$4 out=$5 port=5554
export EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu EMU_STEP_LOG=1
adb() { timeout 300 "$adb_bin" -s "emulator-$port" "$@"; }
server() { adb shell pidof system_server 2>/dev/null | tr -d '\r'; }
mkdir -p "$out"; "$adb_bin" start-server
for run in $(seq "$runs"); do
  d=$out/$run; mkdir -p "$d"
  "$emu" -avd "$avd" -port "$port" -no-audio -verbose >"$d/emu.log" 2>&1 &
  pid=$!
  for _ in $(seq 900); do grep -q '^emu: boot completed in' "$d/emu.log" && break; sleep 0.2; done
  adb root >/dev/null; sleep 3; adb wait-for-device; adb logcat -G 16M; sleep 17
  (while :; do "$adb_bin" -s "emulator-$port" logcat -b main,system,crash,events -v threadtime 2>/dev/null; sleep 1; done >"$d/logcat.txt") &
  lc=$!
  [ -z "${PREP:-}" ] || adb shell "$PREP"
  echo "multiplier $(adb shell getprop ro.hw_timeout_multiplier)"
  was=$(server); ms=; restarts=0
  for step in 1h 24h 24h 24h 24h 24h; do
    from=$(date +%s%3N); reply=$(adb emu clock step $step | tr -d '\r' | head -1)
    ms="$ms $(($(date +%s%3N) - from))"; echo "$step: $reply" >>"$d/steps.txt"; sleep 2
    now=$(server); [ "$now" = "$was" ] || { restarts=$((restarts + 1)); was=$now; }
  done
  for _ in $(seq 9); do sleep 10; now=$(server); [ "$now" = "$was" ] || { restarts=$((restarts + 1)); was=$now; }; done
  boots=$(grep -c '^emu: boot completed in' "$d/emu.log")
  kills=$(grep -ac 'WATCHDOG KILLING' "$d/logcat.txt"); anrs=$(grep -ac 'am_anr' "$d/logcat.txt")
  z=$(grep -ac "Exit zygote because system server" "$d/logcat.txt")
  bad=0; [ "$restarts" = 0 ] && [ "$boots" = 1 ] && [ "$kills" = 0 ] && [ "$z" = 0 ] || bad=1
  echo "RUN $run bad=$bad restarts=$restarts boots=$boots watchdog=$kills zygote=$z anrs=$anrs server=${was:-none} ms:$ms | unsettled $(grep -c 'settled false' "$d/emu.log") of $(grep -c '^emu: settle ' "$d/emu.log")"
  grep -aE 'WATCHDOG KILLING|GOODBYE|Exit zygote|am_anr|Checkpoint commit' "$d/logcat.txt" | cut -c1-300 | head -12
  grep -aE "received signal 9|sys.powerctl=" "$ANDROID_AVD_HOME/$avd.avd/simee/console.log" | grep -a zygote\\\|powerctl | tail -4 | cut -c1-240
  { kill "$lc"; pkill -P "$lc"; } 2>/dev/null
  kill -INT "$pid"; for _ in $(seq 60); do kill -0 "$pid" 2>/dev/null || break; sleep 1; done; kill -KILL "$pid" 2>/dev/null; wait "$pid" 2>/dev/null
done
exit 0
