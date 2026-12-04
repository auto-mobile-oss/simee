#!/usr/bin/env bash
# What HTTPS inspection adds per request (#712), on loopback: no device, so it runs on any host
# with cargo.
#
#   scripts/bench/proxy-tls.sh [--connects N] [--requests N] [--mb N] [--rounds N] [--quick]
#                              [--out DIR]
#
# Each round runs the proxy_bench_tls example once: a loopback TLS origin with its own CA,
# reached three ways in one process: direct (no proxy), through the shaping proxy with
# inspection off (a CONNECT tunnel, TLS to the origin end to end) and with it on (the proxy ends
# the client's TLS with a leaf from the simee CA and starts its own to the origin). It records, per
# path: a new connection to a host name the proxy hasn't seen (a leaf is made) to the first byte
# and to the end of a 1 KiB response, --connects (200) times, p50 and p95; the same to one name
# already seen (the leaf cached); a 1 KiB request on an open connection, --requests (2000) times,
# p50 and p95; and one --mb (64) MiB response, first byte, total, MB/s and the process's CPU ms per
# MB (the client and origin are in the process too, so what a path adds is its value minus
# direct's). Tunnel minus direct is the proxy without inspection; inspected minus tunnel is what
# inspection adds. --quick: one round at a fifth of the counts.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
connects=200
requests=2000
mb=64
while [ $# -gt 0 ]; do
  case $1 in
    --connects | --requests | --mb)
      [ $# -ge 2 ] || bench_die "$1 needs a number"
      case $2 in '' | *[!0-9]*) bench_die "$1 $2: not a number" ;; *) ;; esac
      case $1 in
        --connects) connects=$2 ;;
        --requests) requests=$2 ;;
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
  mb=$((mb / 5))
fi
command -v cargo >/dev/null 2>&1 || bench_skip "no cargo to build the proxy_bench_tls example"
bench_start proxy-tls
bench_log "building the proxy_bench_tls example"
(cd "$BENCH_REPO" && cargo build -q --release -p simee-netshape --features inspect --example proxy_bench_tls) || bench_die "cargo build --example proxy_bench_tls failed"
bin="${CARGO_TARGET_DIR:-$BENCH_REPO/target}/release/examples/proxy_bench_tls"

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  json="$BENCH_WORK/round-$BENCH_ROUND.json"
  if ! "$bin" --connects "$connects" --requests "$requests" --mb "$mb" >"$json" 2>"${json%.json}.log"; then
    tail -5 "${json%.json}.log" >&2
    bench_sample inspected failures 1
    continue
  fi
  bench_log "$(cat "$json")"
  python3 -I -c '
import json, sys
j = json.load(open(sys.argv[1]))
rows = [
    ("cold", "ttfb_ms_p50", "loopback https new host, new connection to first byte p50, ms"),
    ("cold", "ttfb_ms_p95", "loopback https new host, new connection to first byte p95, ms"),
    ("cold", "total_ms_p50", "loopback https new host, new connection to 1 KiB response p50, ms"),
    ("cold", "total_ms_p95", "loopback https new host, new connection to 1 KiB response p95, ms"),
    ("warm", "ttfb_ms_p50", "loopback https known host, new connection to first byte p50, ms"),
    ("warm", "ttfb_ms_p95", "loopback https known host, new connection to first byte p95, ms"),
    ("warm", "total_ms_p50", "loopback https known host, new connection to 1 KiB response p50, ms"),
    ("warm", "total_ms_p95", "loopback https known host, new connection to 1 KiB response p95, ms"),
    ("open", "request_us_p50", "loopback https request on an open connection p50, us"),
    ("open", "request_us_p95", "loopback https request on an open connection p95, us"),
    ("large", "ttfb_ms", "loopback https large response first byte, ms"),
    ("large", "total_ms", "loopback https large response total, ms"),
    ("large", "mb_s", "loopback https large response throughput, mb/s"),
    ("large", "cpu_ms_per_mb", "loopback https large response process cpu per mb, ms"),
]
for arm in ("direct", "tunnel", "inspected"):
    for group, key, metric in rows:
        value = j[arm][group].get(key)
        if value is not None:
            print(f"{arm}\t{metric}\t{value}")
' "$json" | while IFS=$'\t' read -r arm metric value; do bench_sample "$arm" "$metric" "$value"; done
done
bench_finish "direct,tunnel,inspected" "Loopback, one process: TLS origin, shaping proxy (default profile, no limits) and client; $connects new connections per name case, $requests open-connection requests, one $mb MiB response per round. Tunnel minus direct is the proxy without inspection; inspected minus tunnel is what inspection adds."
