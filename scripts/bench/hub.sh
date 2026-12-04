#!/usr/bin/env bash
# One shared encoder against a private encoder per consumer (#1039): the cost of an encoder per
# device's several consumers (a WHIP stream, a recorder, the always-on ring) with and without
# `sim_encode::hub`. No device and no emulator: a synthetic app drawer, OpenH264 on Linux.
#
#   scripts/bench/hub.sh [--consumers "1 2 3 5"] [--size WxH] [--max-size N] [--fps N]
#                        [--seconds S] [--bitrate BPS] [--dry-run] [--no-quiet-gate]
#                        [--rounds N] [--quick] [--out DIR]
#
# Each round, for each count in --consumers, runs the hub_bench example for --seconds (10): the
# private arm (every consumer runs its own encode loop and encoder, as every stream did before the
# hub) and then the shared arm (every consumer subscribes to one hub), on the same pre-rendered
# screens presented at 60 fps and encoded at the cap. Records, per arm: encoder sessions opened,
# encode calls, process CPU (% of a core), and across the consumers the lowest delivered fps, the
# gap between access units (median, p95, max, worst consumer) and the share of gaps longer than
# 1.5 frames. Defaults: --consumers "1 3", --size 1080x2400, --max-size 1280, --fps 30,
# Constrained Baseline at 4 Mbit/s. --quick: one round of 3 s.
# --dry-run prints the plan and exits before building or measuring anything.
# Reproduces docs/benchmarks.md "Not yet measured": the shared encoder.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
counts="1 3"
size=1080x2400
max_size=1280
fps=30
seconds=10
bitrate=4000000
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --consumers)
      counts=$2
      shift 2
      ;;
    --size)
      size=$2
      shift 2
      ;;
    --max-size)
      max_size=$2
      shift 2
      ;;
    --fps)
      fps=$2
      shift 2
      ;;
    --seconds)
      seconds=$2
      shift 2
      ;;
    --bitrate)
      bitrate=$2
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
[ "$BENCH_QUICK" = 1 ] && seconds=3
for n in $counts; do
  case $n in '' | *[!0-9]* | 0) bench_die "--consumers wants positive numbers, got \"$counts\"" ;; *) ;; esac
done
case $size in [0-9]*x[0-9]*) ;; *) bench_die "--size $size: expected WxH" ;; esac

if [ "$dry" = 1 ]; then
  cat <<EOF2
hub.sh plan (dry run: nothing is built or measured)
  example       hub_bench (cargo build --release -p simee-encode --features openh264 --example hub_bench)
  consumers     $counts (one arm pair per count)
  screen        synthetic app drawer $size, capped at ${max_size} (0: full), presented at 60 fps, encoded at $fps fps
  encoder       OpenH264, Constrained Baseline, $bitrate bit/s
  rounds        $BENCH_ROUNDS, ${seconds} s per arm; private arm first, then shared
  quiet gate    $([ "$BENCH_QUIET_GATE" = 1 ] && echo "on (scripts/bench/quiet.sh)" || echo "off (--no-quiet-gate): load is recorded, not gated")
  measures      encoder sessions, encode calls, process CPU, fps, gap p50/p95/max, late share
  results       $BENCH_OUT/hub-<time>.json (+ host record)
  host          $(uname -sm), $(getconf _NPROCESSORS_ONLN) CPUs
EOF2
  exit 0
fi

[ "$(uname -s)" = Linux ] || bench_skip "this runs OpenH264 (Linux); macOS's VideoToolbox arm is not wired"
command -v c++ >/dev/null 2>&1 || command -v g++ >/dev/null 2>&1 || bench_skip "OpenH264 builds from C++ source: no c++ or g++"
bench_start hub
bench_log "building the hub_bench example (OpenH264 from source)"
(cd "$BENCH_REPO" && cargo build -q --release -p simee-encode --features openh264 --example hub_bench) || bench_die "cargo build --example hub_bench failed"
bin="${CARGO_TARGET_DIR:-$BENCH_REPO/target}/release/examples/hub_bench"

arms=""
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for n in $counts; do
    json="$BENCH_WORK/round-$BENCH_ROUND-$n.json"
    if ! "$bin" --consumers "$n" --size "$size" --max-size "$max_size" --fps "$fps" --seconds "$seconds" --bitrate "$bitrate" >"$json" 2>"${json%.json}.log"; then
      tail -5 "${json%.json}.log" >&2
      bench_sample "$n consumers, shared" "encode calls" failed
      continue
    fi
    bench_log "$(cat "$json")"
    for arm in shared private; do
      label="$n consumers, $arm"
      case ",$arms," in *",$label,"*) ;; *) arms="${arms:+$arms,}$label" ;; esac
    done
    python3 -I -c '
import json, sys
j = json.load(open(sys.argv[1]))
for arm in ("shared", "private"):
    a = j[arm]
    c = a["consumers"]
    rows = [
        ("encoder sessions", a["encoder_sessions"]),
        ("encode calls", a["encode_calls"]),
        ("process CPU, % of a core", a["cpu_pct_of_a_core"]),
        ("lowest consumer fps", min(x["fps"] for x in c)),
        ("gap p50, ms", max(x["gap_ms_p50"] for x in c)),
        ("gap p95, ms (worst consumer)", max(x["gap_ms_p95"] for x in c)),
        ("gap max, ms (worst consumer)", max(x["gap_ms_max"] for x in c)),
        ("gaps over 1.5 frames, share (worst consumer)", max(x["late_share"] for x in c)),
        ("units lost to a full queue", sum(x["dropped"] for x in c)),
    ]
    for metric, value in rows:
        print(f"{arm}\t{metric}\t{value}")
' "$json" | while IFS=$'\t' read -r arm metric value; do bench_sample "$n consumers, $arm" "$metric" "$value"; done
  done
done
asm=with
if [ -n "${OPENH264_NO_ASM:-}" ] || ! command -v nasm >/dev/null 2>&1; then asm=without; fi
bench_finish "$arms" "OpenH264 built $asm x86 assembly, a synthetic app drawer $size capped at $max_size, presented at 60 fps and encoded at $fps fps for ${seconds} s per arm; shared: one hub, private: an encode loop per consumer."
