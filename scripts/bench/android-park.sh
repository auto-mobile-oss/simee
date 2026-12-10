#!/usr/bin/env bash
# Parking an Android device on emu (#2717): host CPU while parked, and a lease's time to adb.
#
#   scripts/bench/android-park.sh [--image DIR] [--avd NAME --port N] [--window S] [--idle-window S]
#                                 [--simee BIN] [--emu BIN] [--rounds N] [--quick] [--out DIR]
#
# One API 36 phone (4 vCPUs, 2 GB) under a private `simee serve`. Each round: `settle`, then (unless
# --idle-window 0) the emu process tree's CPU over --idle-window s (120) running idle, then `park`,
# the same over --window s (120) parked, then `device_lease {action: acquire}` (which unparks it:
# `clock resume`, adb's shell answering, the wall clock stepped) and the first `adb shell echo ok`
# after it, then the lease released. CPU is the emu process tree's user plus system time
# (`ps -o time`), as % of one core.
#
# By default the run creates its AVD (emu -create-avd), boots it with emu -no-window and deletes it
# at the end. --avd NAME --port N measure an AVD already running under emu on console port N
# instead (booted however the caller boots devices, for instance through a boot gate); the run
# leaves it running, unparked and unleased. Defaults: --image system-images/android-36/google_apis/
# arm64-v8a, --port 5720. --quick: one round, --window 20 --idle-window 20.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/google_apis/arm64-v8a
port=5720
avd=""
window=""
idle_window=""
while [ $# -gt 0 ]; do
  case $1 in
    --image)
      image=$2
      shift 2
      ;;
    --avd)
      avd=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    --window)
      window=$2
      shift 2
      ;;
    --idle-window)
      idle_window=$2
      shift 2
      ;;
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    --emu)
      BENCH_EMU=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  window=${window:-20}
  idle_window=${idle_window:-20}
fi
window=${window:-120}
idle_window=${idle_window:-120}
serial="emulator-$port"
bench_refuse_protected_port "$port"
android_env
export ANDROID_HOME
if [ -n "$avd" ]; then
  bench_refuse_protected "$avd"
  bench_target "$avd" "$serial"
else
  image_dir "$image"
  android_port "$port"
fi
bench_start android-park
simee_ready
sock_dir
serve_start "$BENCH_SIMEE" "$SOCK_DIR/s.sock"
owner="bench-park-$$"

# call METHOD JSON: one API call through the run's serve, its answer on stdout.
call() {
  with_timeout "$BENCH_SIMEE" call "$1" "$2" --socket "$SOCK_DIR/s.sock"
}

if [ -n "$avd" ]; then
  emu_pid=$(lsof -nP -t -iTCP:"$port" -sTCP:LISTEN 2>/dev/null | head -1)
  [ -n "$emu_pid" ] || bench_die "nothing listens on console port $port: boot $avd there first"
  grep -q emu < <(bench_pid_cmd "$emu_pid") || bench_die "port $port is $(bench_pid_cmd "$emu_pid"), not emu"
  bench_log "measuring $avd (emu pid $emu_pid, $serial)"
  # Left as found, whatever a round was cut off in: unparked (in process, as the serve has stopped
  # by then; the lease went with it).
  bench_on_exit with_timeout env SIMEE_IN_PROCESS=1 "$BENCH_SIMEE" unpark "$avd" ">/dev/null"
else
  emu_ready
  avd="bench-park-$$"
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048
  android_boot emu "$avd" "$port" "$BENCH_WORK/boot.log" || bench_die "$avd didn't boot"
  emu_pid=$BOOT_PID
  bench_log "booted $avd in ${BOOT_S}s"
fi
dev="\"platform\":\"android\",\"device\":\"$avd\""

# cpu_pct W: the emu tree's CPU over the next W s, as "percent cpu_s".
cpu_pct() {
  local c0 c1 w0 w
  c0=$(cpu_s "$emu_pid")
  w0=$(now)
  sleep "$1"
  c1=$(cpu_s "$emu_pid")
  w=$(since "$w0" 3)
  awk -v a="$c0" -v b="$c1" -v w="$w" 'BEGIN { printf "%.2f %.2f\n", 100 * (b - a) / w, b - a }'
}

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  call settle "{$dev,\"timeout_s\":300}" >"$BENCH_WORK/settle.json" || bench_die "settle $avd failed: $(cat "$BENCH_WORK/settle.json")"
  if [ "$idle_window" != 0 ]; then
    read -r pct cs < <(cpu_pct "$idle_window")
    bench_sample emu "running idle: host CPU over $idle_window s, % of a core" "$pct"
  fi
  t0=$(now)
  call park "{$dev}" >"$BENCH_WORK/park.json" || bench_die "park $avd failed: $(cat "$BENCH_WORK/park.json")"
  bench_sample emu "park call, ms" "$(awk -v s="$(since "$t0" 3)" 'BEGIN { printf "%.0f", 1000 * s }')"
  read -r pct cs < <(cpu_pct "$window")
  # Still parked at the end of the window: anything else that unparked it (another simee process
  # calling a method on it) would leave a running device's CPU in the parked figure.
  call devices '{"platform":"android"}' >"$BENCH_WORK/devices.json" || bench_die "devices failed"
  still=$(python3 -I -c 'import json, sys
print(next((1 if d.get("parked") else 0 for d in json.load(open(sys.argv[1])) if d.get("udid") == sys.argv[2]), 0))' "$BENCH_WORK/devices.json" "$avd")
  bench_sample emu "still parked at the end of the window (1 yes, 0 no)" "$still"
  # Only a round that stayed parked and was unparked by the lease enters the parked and lease figures.
  if [ "$still" = 1 ]; then
    bench_sample emu "parked: host CPU over $window s, % of a core" "$pct"
    bench_sample emu "parked: host CPU over $window s, CPU-s" "$cs"
  else
    bench_log "round $BENCH_ROUND: $avd was unparked during the window; its parked CPU and lease figures are left out"
  fi
  t0=$(now)
  call device_lease "{$dev,\"action\":\"acquire\",\"owner\":\"$owner\",\"ttl_s\":120}" >"$BENCH_WORK/lease.json" ||
    bench_die "device_lease $avd failed: $(cat "$BENCH_WORK/lease.json")"
  lease_s=$(since "$t0" 3)
  answered=never
  deadline=$((SECONDS + 30))
  while [ "$SECONDS" -lt "$deadline" ]; do
    if [ "$(with_timeout "$BENCH_ADB" -s "$serial" shell echo ok 2>/dev/null | tr -d '\r')" = ok ]; then
      answered=$(awk -v s="$(since "$t0" 3)" 'BEGIN { printf "%.0f", 1000 * s }')
      break
    fi
    sleep 0.05
  done
  unparked=$(grep -c '"unparked": true' "$BENCH_WORK/lease.json")
  bench_sample emu "the lease unparked it (1 yes, 0 no)" "$unparked"
  if [ "$still" = 1 ] && [ "$unparked" = 1 ]; then
    bench_sample emu "lease of the parked device (unparks it), ms" "$(awk -v s="$lease_s" 'BEGIN { printf "%.0f", 1000 * s }')"
    bench_sample emu "lease call until adb shell echo ok answers, ms" "$answered"
  else
    bench_log "round $BENCH_ROUND: the lease didn't unpark $avd; its lease figures are left out"
  fi
  call device_lease "{$dev,\"action\":\"release\",\"owner\":\"$owner\"}" >/dev/null || bench_log "releasing the lease failed"
  cp "$BENCH_WORK/park.json" "$BENCH_OUT/android-park-$$-$BENCH_ROUND-park.json"
  cp "$BENCH_WORK/lease.json" "$BENCH_OUT/android-park-$$-$BENCH_ROUND-lease.json"
  bench_checkpoint emu "AVD $avd, 4 vCPUs, 2 GB; simee park, then device_lease acquire. Answers: $BENCH_OUT/android-park-$$-*.json."
done
[ -n "${BOOT_PID:-}" ] && android_stop "$BOOT_PID" "$port"
bench_finish emu "AVD $avd, 4 vCPUs, 2 GB; simee park, then device_lease acquire. Answers: $BENCH_OUT/android-park-$$-*.json."
