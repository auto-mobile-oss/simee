#!/usr/bin/env bash
# The loom models. The frame ring's seqlock (#2285): every schedule passes, and with either side's
# fences taken out the model must find a torn frame, so a model that stopped looking fails too. The
# vCPUs' TLB shootdown (#6227): every schedule passes.
#
#   scripts/check-loom.sh
#
# `--cfg loom` rebuilds every dependency, so it builds in a target directory of its own.
set -euo pipefail
cd "$(dirname "$0")/.."
export CARGO_TARGET_DIR=${LOOM_TARGET_DIR:-target/loom}
test_with() { RUSTFLAGS="--cfg loom $1" cargo test --locked --release -p simee-seqlock --test ring; }

test_with ""
RUSTFLAGS="--cfg loom" cargo test --locked --release -p simee-emu-shootdown --test handshake
log=$(mktemp "${TMPDIR:-/tmp}/simee-loom-XXXXXX")
trap 'rm -f "$log"' EXIT
for missing in no_writer_fence no_reader_fences; do
  if test_with "--cfg simee_$missing" >"$log" 2>&1; then
    echo "check-loom: with $missing the model still passes: it no longer checks the fences" >&2
    exit 1
  fi
  if ! grep -q "accepted a torn or rewritten frame" "$log"; then
    cat "$log" >&2
    echo "check-loom: with $missing it failed for another reason" >&2
    exit 1
  fi
  echo "ok: $missing is found"
done
