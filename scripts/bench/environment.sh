#!/usr/bin/env bash
# Frame time of the desktop's 3D view with each environment effect at each quality level (#1384):
# no device and no simulator service, so it runs on any host the desktop builds on.
#
#   scripts/bench/environment.sh [--environments "off daylight ..."] [--qualities "low medium high auto"]
#                                [--devices "1 4 9"] [--frames N] [--warmup N] [--size WxH]
#                                [--bin PATH] [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# Each round, for each --devices count (default 1), environment and quality, renders the desktop's
# headless `environment-bench` scene for --frames frames (600) with the frame log on
# (SIMEE_FRAME_LOG, docs/desktop.md "Environment effects"): that many phones in the 3D view at 3/4,
# the environment the API would save (`{"name": ..., "quality": ...}`; `auto` leaves the quality to
# the governor; `off` is the studio's glass, the baseline) and the hand's sway running. It records
# the scene passes' GPU time p50 and p95 (timestamp queries, summed over the panes: what the
# governor meters), the frame's CPU time, the frame interval when frames come under 250 ms apart,
# the share of frames whose GPU time is over the 60 fps budget, the governor's steps and the quality
# it ended at. The first --warmup frames (30) are left out of the percentiles. The frame logs are
# kept beside the result (environment-logs-<time>/, one per run and round):
# `python3 -I scripts/bench/environment.py steps <log>` lists the governor's steps.
#
# Defaults: every environment the desktop knows (`simee-desktop --list-environments`) and `off`,
# qualities "low medium high auto", the default window (1340x870 points). --quick: one round of 60
# frames. --bin skips the build (a `--features tooling` release build of desktop/).
#
# The publishable row is an Apple silicon Mac's (docs/benchmarks.md "Desktop: environment
# effects" says how). A software rasterizer's run (Linux lavapipe, Windows WARP) is labeled so:
# frames there are seconds apart, so the interval is empty and the governor is never fed.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
environments=""
qualities="low medium high auto"
devices="1"
frames=""
warmup=""
size=""
bin=""
while [ $# -gt 0 ]; do
  case $1 in
    --environments | --qualities | --devices | --frames | --warmup | --size | --bin)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --environments) environments=$2 ;;
        --qualities) qualities=$2 ;;
        --devices) devices=$2 ;;
        --frames) frames=$2 ;;
        --warmup) warmup=$2 ;;
        --size) size=$2 ;;
        *) bin=$2 ;;
      esac
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
# --quick shortens what --frames and --warmup didn't set.
if [ "$BENCH_QUICK" = 1 ]; then
  : "${frames:=60}" "${warmup:=5}"
fi
: "${frames:=600}" "${warmup:=30}"
for q in $qualities; do
  case $q in low | medium | high | auto) ;; *) bench_die "--qualities: $q is not low, medium, high or auto" ;; esac
done
for n in $devices; do
  case $n in [1-9]) ;; *) bench_die "--devices: $n is not 1 to 9" ;; esac
done
case $frames$warmup in
  *[!0-9]*) bench_die "--frames and --warmup are whole numbers" ;;
  *) ;;
esac
[ "$frames" -gt "$warmup" ] || bench_die "--frames ($frames) must be more than --warmup ($warmup)"
command -v python3 >/dev/null 2>&1 || bench_skip "needs python3"

# Built before the gate, so the gate waits out the build's own load.
if [ -z "$bin" ]; then
  command -v cargo >/dev/null 2>&1 || bench_skip "no cargo to build the desktop (or pass --bin)"
  bench_log "building the desktop (release, --features tooling: the headless flags)"
  (cd "$BENCH_REPO/desktop" && cargo build -q --release --features tooling) || bench_die "cargo build in desktop/ failed"
  bin="${CARGO_TARGET_DIR:-$BENCH_REPO/desktop/target}/release/simee-desktop"
fi
[ -x "$bin" ] || bench_die "$bin is not an executable"
if [ -z "$environments" ]; then
  listed=$("$bin" --list-environments) || bench_die "$bin --list-environments failed"
  environments="off $(echo "$listed" | tr '\n' ' ')"
fi

bench_start environment
logs="$BENCH_OUT/environment-logs-$(date +%Y%m%d-%H%M%S)"
mkdir -p "$logs"
sizeflag=()
[ -z "$size" ] || sizeflag=(--size "$size")
arms=""
adapter=""
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for n in $devices; do
    if [ "$n" = 1 ]; then phones="1 device"; else phones="$n devices"; fi
    for env in $environments; do
      for q in $qualities; do
        if [ "$env" = off ]; then
          # Off has no quality: one arm, run once.
          [ "$q" = "${qualities%% *}" ] || continue
          arm="off, $phones"
          settings=off
        else
          arm="$env $q, $phones"
          if [ "$q" = auto ]; then settings="{\"name\": \"$env\"}"; else settings="{\"name\": \"$env\", \"quality\": \"$q\"}"; fi
        fi
        case ",$arms," in *",$arm,"*) ;; *) arms="${arms:+$arms,}$arm" ;; esac
        log="$logs/round-$BENCH_ROUND-$env-$q-$n.jsonl"
        rm -f "$log"
        if ! SIMEE_ENVIRONMENT=$settings SIMEE_BENCH_DEVICES=$n SIMEE_FRAME_LOG=$log \
          "$bin" --snap "$BENCH_WORK/snap.png" --scene environment-bench --frames "$frames" ${sizeflag[@]+"${sizeflag[@]}"} \
          >"$BENCH_WORK/run.log" 2>&1; then
          tail -5 "$BENCH_WORK/run.log" >&2
          bench_sample "$arm" "failures" 1
          continue
        fi
        [ -s "$log" ] || {
          tail -5 "$BENCH_WORK/run.log" >&2
          bench_die "$arm: the desktop wrote no frame log ($log): a build before SIMEE_FRAME_LOG?"
        }
        [ -n "$adapter" ] || adapter=$(python3 -I "$BENCH_DIR/environment.py" adapter "$log")
        python3 -I "$BENCH_DIR/environment.py" summary "$log" --warmup "$warmup" |
          while IFS=$'\t' read -r metric value; do bench_sample "$arm" "$metric" "$value"; done
        [ "$q" != auto ] || python3 -I "$BENCH_DIR/environment.py" steps "$log" | while read -r line; do bench_log "$line"; done
      done
    done
  done
done
bench_log "frame logs: $logs"
bench_finish "$arms" "Drawn by ${adapter:-an unknown adapter}. Headless --snap --frames $frames (the first $warmup left out) of the desktop's environment-bench scene, ${size:-the default 1340x870} window, the hand's sway running; GPU time is the scene passes' timestamp queries summed over the panes. Frame logs: $logs."
