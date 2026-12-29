#!/usr/bin/env bash
# Model-checks docs/specs/BrokerLease.tla with tlala (#2792, #5163): every config, each with the outcome
# docs/specs/README.md lists. A config that should pass must pass; a seeded-gap config must fail
# with the stated exit code (12 invariant, 13 property), so a spec that stops finding its gap
# fails here too.
#
#   scripts/check-broker-lease.sh
#
# The pinned binary comes from scripts/tlala-fetch.sh unless TLALA names one. Not run by PR CI.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

if (($#)); then
  echo "usage: $0" >&2
  exit 2
fi

tlala=${TLALA:-$(scripts/tlala-fetch.sh)} || exit 1
logs=$(mktemp -d "${TMPDIR:-/tmp}/simee-tlala-XXXXXX")
trap 'rm -rf "$logs"' EXIT

fail=0
# config, expected exit code, what it shows
run() {
  local cfg=$1 want=$2 what=$3 rc=0 log
  log=$logs/$cfg.log
  "$tlala" check docs/specs/BrokerLease.tla --config "docs/specs/$cfg" --no-deadlock >"$log" 2>&1 || rc=$?
  if ((rc == want)); then
    echo "ok   $cfg (exit $rc): $what"
  else
    echo "FAIL $cfg: exit $rc, expected $want ($what); log follows" >&2
    tail -30 "$log" >&2
    fail=1
  fi
}

run BrokerLease.cfg 0 "safety, the design as written"
run BrokerLeaseAcquireNoLock.cfg 12 "NoForeignWrite violated (finding 1)"
run BrokerLeaseRevertNoLock.cfg 12 "RevertComplete violated (finding 3)"
run BrokerLeaseNoResumeBudget.cfg 13 "EventuallyReleased violated (finding 2)"
run BrokerLeaseLiveness.cfg 0 "ReleasedIfMaintainerRecovers"
exit $fail
