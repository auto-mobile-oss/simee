#!/usr/bin/env bash
# The injected network shaper's cost per call on its hot paths (#1239): the C core's own
# microbenchmark, crates/sim-netshape/native/netshape_test.c's `bench`, built with the host's C
# compiler, run once per round under the quiet-host gate.
#
#   scripts/bench/netshape.sh [--cc CC] [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# Builds the test program with `CC -std=gnu11 -O2 -pthread` (CC: --cc, else $CC, else cc; Apple
# clang on a Mac), then each round runs `netshape_test bench` and records ns per call of: the
# shaper's work around an unshaped socket's send (gate + pace, no syscall), `effective(rule)`, a
# shaped TCP socket's send gate + pace(send) + pace(recv), a UDP `sendto` gate under 8 rules
# (cached match), the uncached `match_rule`, and `getsockopt(SO_TYPE)` (what each send paid before
# the rewrite). The bench's send+recv and write+read "overhead" rows are differences of two syscall
# timings and swing by hundreds of ns on a shared host, so they aren't recorded. No device.
# Reproduces docs/research/netshape-overhead.md's Numbers on this host; the docs/benchmarks.md row
# for a Mac waits on a run that passes the gate (docs/benchmarks-pending.md, #1239).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
cc_bin=${CC:-cc}
while [ $# -gt 0 ]; do
  case $1 in
    --cc)
      [ $# -ge 2 ] || bench_die "--cc needs a compiler"
      cc_bin=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
command -v "$cc_bin" >/dev/null || bench_skip "no C compiler ($cc_bin)"
src="$BENCH_REPO/crates/sim-netshape/native/netshape_test.c"
[ -f "$src" ] || bench_die "no $src"
bench_start netshape
bin="$BENCH_WORK/netshape_test"
"$cc_bin" -std=gnu11 -O2 -pthread -o "$bin" "$src" >"$BENCH_WORK/cc.log" 2>&1 || {
  cat "$BENCH_WORK/cc.log" >&2
  bench_die "building $src with $cc_bin failed"
}
compiler=$("$cc_bin" --version 2>/dev/null | head -1)
bench_log "compiler: $compiler"
# label in the bench's output|measure recorded
measures='unshaped socket: send gate + pace, no syscall|unshaped send gate + pace, ns per call
effective(rule)|effective(rule), ns per call
shaped TCP: send gate + pace(send) + pace(recv)|shaped TCP send gate + pace send + recv, ns per call
UDP sendto remote, 8 rules: gate (cached match)|UDP sendto gate under 8 rules (cached), ns per call
UDP sendto remote, 8 rules: match_rule (uncached)|match_rule uncached (8 rules, 64 names), ns per call
getsockopt(SO_TYPE) (what each send used to pay)|getsockopt(SO_TYPE), ns per call'
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  out="$BENCH_WORK/round-$BENCH_ROUND.txt"
  if ! TMPDIR="$BENCH_WORK" "$bin" bench >"$out" 2>&1; then
    cat "$out" >&2
    bench_die "round $BENCH_ROUND: netshape_test bench failed"
  fi
  while IFS='|' read -r label name; do
    # A row is the label padded to 58 columns, then the value and "ns".
    value=$(awk -v l="$label" 'index($0, l) == 1 && $NF == "ns" { print $(NF - 1); exit }' "$out")
    [ -n "$value" ] || bench_die "round $BENCH_ROUND: no \"$label\" row in the bench's output: $(cat "$out")"
    bench_sample netshape "$name" "$value"
  done <<<"$measures"
done
bench_finish netshape "netshape_test.c bench, $compiler, -O2; one run per round (400000-2000000 calls per row)."
