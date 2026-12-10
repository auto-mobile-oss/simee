#!/usr/bin/env bash
# Render throughput of the software scene renderer (`scene_record`'s drawing) for a fixed take at
# 1080p and 4K: a phone turning once through --seconds of output at --fps, supersampled
# --supersample times a side, drawn on every core. No device, no encoder and no window, so it runs
# on any Linux or macOS host with a Rust toolchain.
#
#   scripts/bench/scene-throughput.sh [--size "1920x1080 3840x2160"] [--seconds S] [--fps N]
#                                     [--supersample N] [--depth 8|16] [--rounds N] [--quick] [--out DIR]
#
# Each round runs the scene_throughput example once per --size (default 1920x1080 3840x2160, 10 s at
# 24 fps, supersample 2, 8-bit) and records: seconds of render per second of output (the number to
# read: under 1 renders faster than the take plays), frames per second and the process's peak
# memory (Linux's VmHWM). --quick: one round of 2 s. The take has no post-processing: that stack
# (#3003) isn't built, so the row says so. The video encode isn't in the numbers either.
# Reproduces docs/benchmarks-pending.md "Scene render throughput".
set -uo pipefail
. "$(dirname "$0")/lib.sh"
sizes="1920x1080 3840x2160"
seconds=10
fps=24
ss=2
depth=8
while [ $# -gt 0 ]; do
  case $1 in
    --size)
      sizes=$2
      shift 2
      ;;
    --seconds)
      seconds=$2
      shift 2
      ;;
    --fps)
      fps=$2
      shift 2
      ;;
    --supersample)
      ss=$2
      shift 2
      ;;
    --depth)
      depth=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 1 ] && seconds=2
bench_start scene-throughput
bench_log "building the scene_throughput example"
(cd "$BENCH_REPO" && cargo build -q --release -p simee-body --example scene_throughput) || bench_die "cargo build --example scene_throughput failed"
bin="${CARGO_TARGET_DIR:-$BENCH_REPO/target}/release/examples/scene_throughput"

arms=""
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for size in $sizes; do
    arm="$size, ${seconds} s at ${fps} fps, ss $ss, ${depth}-bit"
    case ",$arms," in *",$arm,"*) ;; *) arms="${arms:+$arms,}$arm" ;; esac
    json="$BENCH_WORK/round-$BENCH_ROUND-$size.json"
    if ! "$bin" --size "$size" --seconds "$seconds" --fps "$fps" --supersample "$ss" --depth "$depth" >"$json" 2>"${json%.json}.log"; then
      tail -5 "${json%.json}.log" >&2
      bench_sample "$arm" "render s per output s" failed
      continue
    fi
    bench_log "$(cat "$json")"
    python3 -I -c '
import json, sys
j = json.load(open(sys.argv[1]))
rows = [
    ("render s per output s", j["render_s_per_output_s"]),
    ("frames per s", j["frames_per_s"]),
    ("peak memory, MB", j["peak_rss_mb"]),
]
for metric, value in rows:
    # No peak memory off Linux: leave the row out rather than report 0.
    if value is not None:
        print(f"{metric}\t{value}")
' "$json" | while IFS=$'\t' read -r metric value; do bench_sample "$arm" "$metric" "$value"; done
  done
done
bench_finish "$arms" "software scene renderer only (no encode, no post-processing), a phone turning once, drawn on $(ncpu) cores."
