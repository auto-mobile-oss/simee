#!/usr/bin/env bash
# The recorder and the always-on ring against the same device with recording off: host CPU and
# memory, frame pacing, bytes per minute, and take start/stop latency (#1059, docs/design/record-playback.md
# "Measure before the ring is on by default").
#
#   scripts/bench/record.sh --device ID [--device-pid PID] [--arms "off ring take:1280 take:full"]
#                           [--activities "idle swipe"] [--window S] [--settle S] [--ring-seconds N]
#                           [--simee BIN] [--dry-run] [--rounds N] [--quick] [--no-quiet-gate] [--out DIR]
#
# ID is a booted device this run measures and leaves as it found it (an iOS UDID or an AVD / emulator
# serial that emu serves): none is created, booted or shut down, and a protected one is refused (lib.sh's
# BENCH_PROTECTED_BUILTIN, plus $BENCH_PROTECTED_DEVICES). Each round, for each arm and each
# activity in turn (the arm order alternating between rounds), starts a fresh `simee serve` on a
# private socket (the recorder and its encoder live in that process, so its tree's CPU and
# resident memory are the recording's cost), applies the arm, lets it settle --settle s (10), then
# measures --window s (30):
#
#   off          nothing armed: the baseline for every other arm (the serve process alone)
#   ring         record_ring {seconds: --ring-seconds (60)} with the default budget and logs
#   ring-nologs  the same with logs: false (the log taps' share is the difference to `ring`)
#   take:1280    record_start with max_size 1280, the default
#   take:full    record_start with max_size 0 (the screen's full size)
#
# Activities: idle, and swipe (a 300 ms swipe every second across the screen's middle, from
# --swipe "X1 Y1 X2 Y2", default "300 900 300 400"; for a phone, as scripts/android-jank.sh's launcher swipes do).
#
# Per cell: the serve process's CPU (% of a core) and RSS (MB), plus the device's own process
# when --device-pid names it (emu's or the simulator's: the recorded device's pacing can slow
# down when its host is busy); `frames` over the window (interval p95 ms, long frames); the arm's
# bytes per minute (the ring's fill growth is capped by its budget, so it reports `fill` at the end
# in MB; a take's `bytes` over the window); and, per arm, the time record_ring / record_start /
# record_stop take (ms).
# Rows 3 to 9 of the issue (density, seek, skew, transcode, concurrent sessions, owner forwarding, the
# Linux encoder) need other scripts or devices and are listed in docs/benchmarks.md "Not yet measured".
#
# --dry-run prints the arms, activities and the commands each would run, and exits before the gate,
# the build and any device. Defaults: --window 30, --settle 10, --arms "off ring ring-nologs take:1280 take:full",
# --activities "idle swipe". --quick: one round, --window 5, --settle 3, arms "off ring", activity idle.
# Not in docs/benchmarks.md yet ("Not yet measured": the recorder and the ring).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
device=""
device_pid=""
arms=""
activities=""
window=""
settle=""
ring_seconds=60
swipe="300 900 300 400"
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --device | --device-pid | --arms | --activities | --window | --settle | --ring-seconds | --swipe | --simee)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --device) device=$2 ;;
        --device-pid) device_pid=$2 ;;
        --arms) arms=$2 ;;
        --activities) activities=$2 ;;
        --window) window=$2 ;;
        --settle) settle=$2 ;;
        --ring-seconds) ring_seconds=$2 ;;
        --swipe) swipe=$2 ;;
        --simee) BENCH_SIMEE=$2 ;;
        *) ;;
      esac
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  window=${window:-5}
  settle=${settle:-3}
  arms=${arms:-"off ring"}
  activities=${activities:-idle}
fi
window=${window:-30}
settle=${settle:-10}
arms=${arms:-"off ring ring-nologs take:1280 take:full"}
activities=${activities:-"idle swipe"}
[ -n "$device" ] || bench_die "--device ID names the booted device to record (an iOS UDID, an AVD name or emulator serial)"
for n in "$window" "$settle" "$ring_seconds"; do
  case $n in '' | *[!0-9]*) bench_die "'$n' is not a whole number of seconds" ;; *) ;; esac
done
read -r -a arm_list <<<"$arms"
read -r -a act_list <<<"$activities"
for a in "${arm_list[@]}"; do
  case $a in off | ring | ring-nologs | take:1280 | take:full) ;; *) bench_die "unknown arm '$a' (off, ring, ring-nologs, take:1280, take:full)" ;; esac
done
for a in "${act_list[@]}"; do
  case $a in idle | swipe) ;; *) bench_die "unknown activity '$a' (idle, swipe)" ;; esac
done
read -r -a swipe_xy <<<"$swipe"
[ ${#swipe_xy[@]} = 4 ] || bench_die "--swipe takes four numbers: X1 Y1 X2 Y2"
bench_refuse_protected "$device"

# arm_calls ARM: the API calls an arm makes, as text (the dry run's output).
arm_calls() {
  case $1 in
    off) echo "(nothing)" ;;
    ring) echo "record_ring {device, seconds: $ring_seconds}" ;;
    ring-nologs) echo "record_ring {device, seconds: $ring_seconds, logs: false}" ;;
    take:1280) echo "record_start {device, video: {max_size: 1280}}; record_stop" ;;
    take:full) echo "record_start {device, video: {max_size: 0}}; record_stop" ;;
    *) ;;
  esac
}
if [ "$dry" = 1 ]; then
  echo "record.sh plan: device $device${device_pid:+ (process $device_pid)}, $BENCH_ROUNDS round(s), settle ${settle} s, window ${window} s"
  for a in "${arm_list[@]}"; do
    for act in "${act_list[@]}"; do
      echo "arm $a / $act: $(arm_calls "$a")$([ "$act" = swipe ] && echo "; swipe ${swipe_xy[*]} every 1 s")"
    done
  done
  echo "measures: serve CPU % of a core, serve RSS MB, frames interval p95 ms and long frames, bytes per minute, call latency ms"
  exit 0
fi

# api METHOD JSON: the result as JSON on stdout; a failed call prints its error on stderr and returns 1.
api() { "$BENCH_SIMEE" call "$1" "$2" --socket "$SOCK" 2>"$BENCH_WORK/api.err" || {
  cat "$BENCH_WORK/api.err" >&2
  return 1
}; }
# jget JSON KEY...: the first of the keys present at the top level of the JSON text; empty if none.
jget() {
  local j=$1
  shift
  printf '%s' "$j" | python3 -I -c '
import json, sys
d = json.load(sys.stdin)
for k in sys.argv[1:]:
    if k in d and d[k] is not None:
        print(d[k]); break' "$@" 2>/dev/null
}
ms_since() { awk -v a="$(now)" -v b="$1" 'BEGIN { printf "%.1f", (a - b) * 1000 }'; }

bench_target "$device"
bench_start record
simee_ready
sock_dir
SOCK="$SOCK_DIR/record.sock"
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  order=("${arm_list[@]}")
  if [ $((BENCH_ROUND % 2)) = 0 ]; then
    order=()
    for ((i = ${#arm_list[@]} - 1; i >= 0; i--)); do order+=("${arm_list[i]}"); done
  fi
  for arm in "${order[@]}"; do
    for act in "${act_list[@]}"; do
      cell="$arm, $act"
      rm -f "$SOCK"
      serve_start "$BENCH_SIMEE" "$SOCK"
      spid=$SERVE_PID
      id=""
      t=$(now)
      case $arm in
        off) ;;
        ring | ring-nologs)
          p="{\"device\":\"$device\",\"seconds\":$ring_seconds"
          [ "$arm" = ring-nologs ] && p="$p,\"logs\":false"
          api record_ring "$p}" >/dev/null || {
            bench_sample "$cell" "ring arm, ms" failed
            bench_stop_pid "$spid"
            continue
          }
          bench_sample "$cell" "record_ring arm, ms" "$(ms_since "$t")"
          ;;
        take:*)
          out=$(api record_start "{\"device\":\"$device\",\"lease_s\":0,\"keep\":false,\"video\":{\"max_size\":$([ "$arm" = take:full ] && echo 0 || echo 1280)}}") || {
            bench_sample "$cell" "record_start, ms" failed
            bench_stop_pid "$spid"
            continue
          }
          bench_sample "$cell" "record_start, ms" "$(ms_since "$t")"
          id=$(jget "$out" id)
          ;;
        *) ;;
      esac
      sleep "$settle"
      api frames "{\"device\":\"$device\",\"window_s\":1}" >/dev/null 2>&1 # starts the monitor
      c0=$(cpu_s "$spid")
      d0=""
      [ -n "$device_pid" ] && d0=$(cpu_s "$device_pid")
      w0=$(now)
      if [ "$act" = swipe ]; then
        while [ "$(since "$w0" 1 | cut -d. -f1)" -lt "$window" ]; do
          s0=$(now)
          api swipe "{\"device\":\"$device\",\"x1\":${swipe_xy[0]},\"y1\":${swipe_xy[1]},\"x2\":${swipe_xy[2]},\"y2\":${swipe_xy[3]},\"duration_ms\":300}" >/dev/null 2>&1
          rest=$(awk -v s="$s0" -v n="$(now)" 'BEGIN { r = 1 - (n - s); if (r > 0) print r; else print 0 }')
          sleep "$rest"
        done
      else
        sleep "$window"
      fi
      c1=$(cpu_s "$spid")
      w=$(since "$w0" 3)
      fr=$(api frames "{\"device\":\"$device\",\"window_s\":$((window > 10 ? 10 : window))}" 2>/dev/null || echo '{}')
      bench_sample "$cell" "serve host CPU, % of a core" "$(awk -v a="$c0" -v b="$c1" -v w="$w" 'BEGIN { printf "%.1f", 100 * (b - a) / w }')"
      bench_sample "$cell" "serve RSS, MB" "$(rss_mb "$spid")"
      if [ -n "$device_pid" ]; then
        bench_sample "$cell" "device host CPU, % of a core" "$(awk -v a="$d0" -v b="$(cpu_s "$device_pid")" -v w="$w" 'BEGIN { printf "%.1f", 100 * (b - a) / w }')"
      fi
      v=$(jget "$fr" interval_p95_ms)
      [ -n "$v" ] && bench_sample "$cell" "frame interval p95, ms" "$v"
      v=$(jget "$fr" long long_frames)
      [ -n "$v" ] && bench_sample "$cell" "long frames, count" "$v"
      case $arm in
        ring | ring-nologs)
          st=$(api record_ring "{\"device\":\"$device\"}" 2>/dev/null || echo '{}')
          v=$(jget "$st" fill)
          [ -n "$v" ] && bench_sample "$cell" "ring fill, MB" "$(awk -v b="$v" 'BEGIN { printf "%.2f", b / 1048576 }')"
          ;;
        take:*)
          st=$(api record_status "{\"id\":\"$id\"}" 2>/dev/null || echo '{}')
          v=$(jget "$st" bytes)
          [ -n "$v" ] && bench_sample "$cell" "take bytes per minute, MB" "$(awk -v b="$v" -v w="$((settle + window))" 'BEGIN { printf "%.2f", b / 1048576 * 60 / w }')"
          t=$(now)
          if api record_stop "{\"id\":\"$id\"}" >/dev/null; then
            bench_sample "$cell" "record_stop, ms" "$(ms_since "$t")"
          else
            bench_sample "$cell" "record_stop, ms" failed
          fi
          ;;
        *) ;;
      esac
      # Stopping serve ends the ring and anything left of a take with it; the device is as it was.
      bench_stop_pid "$spid"
    done
  done
done
bench_finish "" "Device $device${device_pid:+, process $device_pid}; each cell a fresh simee serve (the recorder's process), settle ${settle} s then ${window} s; ring ${ring_seconds} s at the default budget; swipe ${swipe_xy[*]} every second. Baseline: the off arm."
