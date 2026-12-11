#!/usr/bin/env bash
# Parking an iOS device (#474, #653): host CPU and memory of a settled device against the same
# device parked, and a lease's time to the first answered call.
#
#   scripts/bench/ios-park.sh [--device-type TYPE] [--runtime ID] [--window S] [--idle-window S]
#                             [--simee BIN] [--rounds N] [--quick] [--out DIR]
#
# One simulator (default "iPhone 17", the newest iOS runtime) booted and settled, under a private
# `simee serve`. Each round: `settle`, then (unless --idle-window 0) the CPU of the device's
# launchd_sim tree over --idle-window s (120) running idle, then `park`, the same over --window s
# (120) parked, then `device_lease {action: acquire}` (which unparks it and waits for readiness)
# and the first answered `apps` call after it, then the lease released. CPU is the tree's user
# plus system time (`ps -o time`) as % of one core; memory is the tree's resident size (RSS) when
# running idle and when parked (parking stops processes, it doesn't return pages: the two are
# expected to match, and the row says so). --quick: one round, --window 20 --idle-window 20.
# The simulator is created and deleted by the run.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
type="iPhone 17"
runtime=""
window=""
idle_window=""
while [ $# -gt 0 ]; do
  case $1 in
    --device-type)
      type=$2
      shift 2
      ;;
    --runtime)
      runtime=$2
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
ios_env
runtime=${runtime:-$(ios_runtime)}
[ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
bench_start ios-park
simee_ready
sock_dir
serve_start "$BENCH_SIMEE" "$SOCK_DIR/s.sock"
owner="bench-park-$$"

# call METHOD JSON: one API call through the run's serve, its answer on stdout.
call() {
  with_timeout "$BENCH_SIMEE" call "$1" "$2" --socket "$SOCK_DIR/s.sock"
}

ios_create "simee-bench-park-$$" "$type" "$runtime"
udid=$IOS_UDID
dev="\"device\":\"$udid\""
"$BENCH_SIMEE" boot "$udid" --settle --timeout 600 >&2 || bench_die "$udid didn't boot"
# The device's process tree root: the launchd_sim that names it.
root=$(pgrep -f "launchd_sim.*$udid" | head -1)
[ -n "$root" ] || bench_die "no launchd_sim for $udid"
bench_log "booted $udid (launchd_sim pid $root)"

# cpu_pct W: the tree's CPU over the next W s, as "percent cpu_s".
cpu_pct() {
  local c0 c1 w0 w
  c0=$(cpu_s "$root")
  w0=$(now)
  sleep "$1"
  c1=$(cpu_s "$root")
  w=$(since "$w0" 3)
  awk -v a="$c0" -v b="$c1" -v w="$w" 'BEGIN { printf "%.2f %.2f\n", 100 * (b - a) / w, b - a }'
}

# parked_flag FILE UDID: 1 when the `devices` answer in FILE lists UDID as parked, else 0.
parked_flag() {
  python3 -I -c 'import json, sys
print(next((1 if d.get("parked") else 0 for d in json.load(open(sys.argv[1])) if d.get("udid") == sys.argv[2]), 0))' "$1" "$2"
}

note="$type ($runtime), a settled clean boot; simee park, then device_lease acquire and the first apps call. Answers: $BENCH_OUT/ios-park-$$-*.json."
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  call settle "{$dev,\"timeout_s\":300}" >"$BENCH_WORK/settle.json" || bench_die "settle $udid failed: $(cat "$BENCH_WORK/settle.json")"
  if [ "$idle_window" != 0 ]; then
    read -r pct cs < <(cpu_pct "$idle_window")
    bench_sample ios "running idle: host CPU over $idle_window s, % of a core" "$pct"
    bench_sample ios "running idle: summed RSS of the device's processes (shared pages counted per process), MB" "$(rss_mb "$root")"
    bench_sample ios "running idle: processes" "$(tree_pids "$root" | wc -l | tr -d ' ')"
  fi
  t0=$(now)
  call park "{$dev}" >"$BENCH_WORK/park.json" || bench_die "park $udid failed: $(cat "$BENCH_WORK/park.json")"
  bench_sample ios "park call, ms" "$(awk -v s="$(since "$t0" 3)" 'BEGIN { printf "%.0f", 1000 * s }')"
  read -r pct cs < <(cpu_pct "$window")
  mem=$(rss_mb "$root")
  # Still parked at the end of the window: anything else that unparked it (another simee process
  # calling a method on it) would leave a running device's CPU in the parked figure.
  call devices '{"platform":"ios"}' >"$BENCH_WORK/devices.json" || bench_die "devices failed"
  still=$(parked_flag "$BENCH_WORK/devices.json" "$udid")
  bench_sample ios "still parked at the end of the window (1 yes, 0 no)" "$still"
  if [ "$still" = 1 ]; then
    bench_sample ios "parked: host CPU over $window s, % of a core" "$pct"
    bench_sample ios "parked: host CPU over $window s, CPU-s" "$cs"
    bench_sample ios "parked: summed RSS of the device's processes (shared pages counted per process), MB" "$mem"
  else
    bench_log "round $BENCH_ROUND: $udid was unparked during the window; its parked and lease figures are left out"
  fi
  t0=$(now)
  call device_lease "{$dev,\"action\":\"acquire\",\"owner\":\"$owner\",\"ttl_s\":120}" >"$BENCH_WORK/lease.json" ||
    bench_die "device_lease $udid failed: $(cat "$BENCH_WORK/lease.json")"
  lease_s=$(since "$t0" 3)
  answered=never
  deadline=$((SECONDS + 30))
  while [ "$SECONDS" -lt "$deadline" ]; do
    if call apps "{$dev}" >"$BENCH_WORK/apps.json" 2>/dev/null; then
      answered=$(awk -v s="$(since "$t0" 3)" 'BEGIN { printf "%.0f", 1000 * s }')
      break
    fi
    sleep 0.05
  done
  after=$(call devices '{"platform":"ios"}' >"$BENCH_WORK/devices.json" && parked_flag "$BENCH_WORK/devices.json" "$udid")
  bench_sample ios "the lease unparked it (1 yes, 0 no)" "$([ "$after" = 0 ] && echo 1 || echo 0)"
  if [ "$still" = 1 ] && [ "$after" = 0 ] && [ "$answered" != never ]; then
    bench_sample ios "lease of the parked device (unparks it, waits for readiness), ms" "$(awk -v s="$lease_s" 'BEGIN { printf "%.0f", 1000 * s }')"
    bench_sample ios "lease call until the first apps call answers, ms" "$answered"
  else
    bench_log "round $BENCH_ROUND: the lease didn't unpark $udid or nothing answered; its lease figures are left out"
  fi
  call device_lease "{$dev,\"action\":\"release\",\"owner\":\"$owner\"}" >/dev/null || bench_log "releasing the lease failed"
  cp "$BENCH_WORK/park.json" "$BENCH_OUT/ios-park-$$-$BENCH_ROUND-park.json"
  cp "$BENCH_WORK/lease.json" "$BENCH_OUT/ios-park-$$-$BENCH_ROUND-lease.json"
  bench_checkpoint ios "$note"
done
ios_shutdown "$udid"
bench_finish ios "$note"
