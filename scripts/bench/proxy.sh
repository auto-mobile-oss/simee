#!/usr/bin/env bash
# What the shaping proxy (crates/sim-netshape/src/proxy.rs) adds with no limits set, on loopback:
# no device, so it runs on any host with cargo.
#
#   scripts/bench/proxy.sh [--connects N] [--requests N] [--parallel N] [--rtts N] [--mb N]
#                          [--rounds N] [--quick] [--out DIR]
#
# Each round runs the proxy_bench example once: a loopback origin, measured direct and through
# the proxy with the default (unshaped) profile, in one process. It records, per path: a new
# connection to the first byte of an echo (proxied: CONNECT and its 200 first), --connects (500)
# times, p50 and p95; a small HTTP request on a new connection (proxied: absolute form, a plain
# HTTP client's), --requests (2000) times one after another, p50 and p95, then the same count
# across --parallel (8) clients, requests per second; a 64-byte round trip on an open connection
# (proxied: inside a tunnel), --rtts (5000) times, p50 and p95; and --mb (512) MiB down one
# connection, MB/s and the process's CPU ms per MB (the client and origin are in the process too,
# so the proxy's share is proxied minus direct). --quick: one round at a fifth of the counts.
# Reproduces the budget in proxy.rs's module docs (#208).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
connects=500
requests=2000
parallel=8
rtts=5000
mb=512
while [ $# -gt 0 ]; do
  case $1 in
    --connects | --requests | --parallel | --rtts | --mb)
      [ $# -ge 2 ] || bench_die "$1 needs a number"
      case $2 in '' | *[!0-9]*) bench_die "$1 $2: not a number" ;; *) ;; esac
      case $1 in
        --connects) connects=$2 ;;
        --requests) requests=$2 ;;
        --parallel) parallel=$2 ;;
        --rtts) rtts=$2 ;;
        *) mb=$2 ;;
      esac
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  connects=$((connects / 5))
  requests=$((requests / 5))
  rtts=$((rtts / 5))
  mb=$((mb / 5))
fi
command -v cargo >/dev/null 2>&1 || bench_skip "no cargo to build the proxy_bench example"
bench_start proxy
bench_log "building the proxy_bench example"
(cd "$BENCH_REPO" && cargo build -q --release -p simee-netshape --example proxy_bench) || bench_die "cargo build --example proxy_bench failed"
bin="${CARGO_TARGET_DIR:-$BENCH_REPO/target}/release/examples/proxy_bench"

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  json="$BENCH_WORK/round-$BENCH_ROUND.json"
  if ! "$bin" --connects "$connects" --requests "$requests" --parallel "$parallel" --rtts "$rtts" --mb "$mb" >"$json" 2>"${json%.json}.log"; then
    tail -5 "${json%.json}.log" >&2
    bench_sample proxied failures 1
    continue
  fi
  bench_log "$(cat "$json")"
  python3 -I -c '
import json, sys
j = json.load(open(sys.argv[1]))
rows = [
    ("loopback connect to first byte p50, ms", "connect_ms_p50"),
    ("loopback connect to first byte p95, ms", "connect_ms_p95"),
    ("loopback request on a new connection p50, ms", "request_ms_p50"),
    ("loopback request on a new connection p95, ms", "request_ms_p95"),
    ("loopback requests in parallel, per s", "requests_per_s"),
    ("loopback round trip p50, us", "rtt_us_p50"),
    ("loopback round trip p95, us", "rtt_us_p95"),
    ("loopback throughput, mb/s", "mb_s"),
    ("loopback process cpu per mb, ms", "cpu_ms_per_mb"),
]
for arm in ("direct", "proxied"):
    for metric, key in rows:
        value = j[arm].get(key)
        if value is not None:
            print(f"{arm}\t{metric}\t{value}")
' "$json" | while IFS=$'\t' read -r arm metric value; do bench_sample "$arm" "$metric" "$value"; done
done
bench_finish "direct,proxied" "Loopback, one process: origin, proxy (default profile, no limits, no inspection) and client; $connects connects, $requests requests ($parallel in parallel), $rtts round trips, $mb MiB per round. Proxied minus direct is what the proxy adds."
