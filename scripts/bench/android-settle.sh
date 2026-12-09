#!/usr/bin/env bash
# Android boot to settled, by window (#2184): emu boots a new AVD (cold: its first boot; warm: a
# later one), then `simee call settle {settle_trace, window_s: W}` through a private
# `simee serve`, replayed at 3, 5 and 10 s. Boot call until settled is launch until
# sys.boot_completed plus the replay's settled_s (the settle call starts when the boot is done).
#
#   scripts/bench/android-settle.sh [--image DIR] [--trace-window W] [--port N] [--simee BIN] [--emu BIN]
#                                   [--rounds N] [--quick] [--out DIR]
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/google_apis/arm64-v8a
port=5720
trace_window=30
while [ $# -gt 0 ]; do
  case $1 in
    --image)
      image=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    --trace-window)
      trace_window=$2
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
android_env
image_dir "$image"
android_port "$port"
export ANDROID_HOME
bench_start android-settle
simee_ready
emu_ready
sock_dir
serve_start "$BENCH_SIMEE" "$SOCK_DIR/s.sock"
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  avd="bench-settle-$$-$BENCH_ROUND"
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  for phase in cold warm; do
    android_boot emu "$avd" "$port" "$BENCH_WORK/boot-$BENCH_ROUND-$phase.log" || bench_die "$avd didn't boot ($phase)"
    bench_sample "$phase" "launch until sys.boot_completed, s" "$BOOT_S"
    "$BENCH_SIMEE" call settle "{\"platform\":\"android\",\"device\":\"$avd\",\"settle_trace\":true,\"window_s\":$trace_window,\"timeout_s\":600}" --socket "$SOCK_DIR/s.sock" >"$BENCH_WORK/settle.json" 2>"$BENCH_WORK/settle.err" || {
      cat "$BENCH_WORK/settle.err" >&2
      android_stop "$BOOT_PID" "$port"
      bench_die "call settle $avd failed"
    }
    cp "$BENCH_WORK/settle.json" "$BENCH_OUT/android-settle-trace-$$-$BENCH_ROUND-$phase.json"
    while IFS=$'\t' read -r metric value; do
      bench_sample "$phase" "$metric" "$value"
    done < <(python3 -I -c 'import json, sys
r = json.load(open(sys.argv[1]))
boot = float(sys.argv[3])
for rp in r["trace"]["replay"]:
    w, at = rp["window_s"], rp["settled_s"]
    if w != int(sys.argv[2]):
        print("%d s window: booted until settled, s\t%s" % (w, "unsettled" if at is None else "%.1f" % at))
        print("%d s window: boot call until settled, s\t%s" % (w, "unsettled" if at is None else "%.1f" % (at + boot)))
        print("%d s window: false settles\t%d" % (w, 0 if rp["unsettled_s"] is None else 1))' "$BENCH_WORK/settle.json" "$trace_window" "$BOOT_S")
    android_stop "$BOOT_PID" "$port"
  done
  avd_delete "$avd"
done
bench_finish "emu" "Image: $IMAGE_DIR, 4 vCPUs, 2048 MB, AVD created ${AVD_MODE:-fresh}; emu boots, then call settle {settle_trace, window_s: $trace_window} replayed at 3, 5 and 10 s. Traces: $BENCH_OUT/android-settle-trace-$$-*.json."
