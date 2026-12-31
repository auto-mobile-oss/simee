#!/usr/bin/env bash
# What one API call costs besides its work (#202): `simee serve` on a kept connection and on a new
# connection per call, and `simee mcp` over stdio.
#
#   scripts/bench/api-call.sh [--simee BIN] [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# Each round starts one private `simee serve` and one `simee mcp`, warms them up, and calls three
# methods that need no device, each up to 2,000 times or for 200 ms per transport: `identity` (a
# no-op), `form_factors` (a small table) and `help` (the method list). A round's value is the mean
# time per call, seen from a Rust client (crates/sim-api/examples/api_overhead.rs), so it holds the
# client's own reads and writes. That client also times `devices`; it is left out here, because it
# lists this host's AVDs and simulators, not the API. Nine rounds after an unrecorded one, about 3 s
# each. --quick: one round.
# Not published yet: docs/benchmarks-pending.md (#202).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
BENCH_ROUNDS=9
while [ $# -gt 0 ]; do
  case $1 in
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
(cd "$BENCH_REPO" && cargo build -q --release -p simee-api --example api_overhead) || bench_die "building the api_overhead example failed"
client="${CARGO_TARGET_DIR:-$BENCH_REPO/target}/release/examples/api_overhead"
bench_start api-call
simee_ready
sock_dir
# The servers under test keep their state, audit log and large results here, not in the user's.
export SIMEE_STATE_DIR="$SOCK_DIR/state"
unset SIMEE_MCP_AUDIT_DIR
# Round 0 is not recorded: the first two rounds of a run read up to half slower than the rest.
for BENCH_ROUND in $(seq 0 "$BENCH_ROUNDS"); do
  "$client" --rounds 1 --socket-dir "$SOCK_DIR" "simee=$BENCH_SIMEE" >"$BENCH_WORK/calls" 2>"$BENCH_WORK/calls.err" || {
    cat "$BENCH_WORK/calls.err" >&2
    bench_die "round $BENCH_ROUND: the calls failed"
  }
  [ "$BENCH_ROUND" = 0 ] && continue
  for method in identity form_factors help; do
    for transport in kept per-call mcp; do
      case $transport in
        kept) arm="kept connection" ;;
        per-call) arm="connection per call" ;;
        *) arm="MCP over stdio" ;;
      esac
      us=$(awk -v t="$transport" -v m="$method" '$1 == t && $2 == m { print $3 }' "$BENCH_WORK/calls")
      bench_sample "$arm" "$method, µs" "${us:-failed}"
    done
  done
done
bench_finish "kept connection,connection per call,MCP over stdio" "A private simee serve and simee mcp each round; a round is the mean of up to 2,000 calls or 200 ms per cell, after a warm-up and an unrecorded round."
