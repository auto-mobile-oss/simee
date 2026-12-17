#!/usr/bin/env bash
# Model-checks docs/specs/BrokerLease.tla with TLC (#2792): every config, each with the outcome
# docs/specs/README.md lists. A config that should pass must pass; a seeded-gap config must fail
# with the stated exit code (12 invariant, 13 property), so a spec that stops finding its gap
# fails here too.
#
#   scripts/check-broker-lease.sh [--quick]     # --quick skips the slow liveness config (about 30 s)
#
# Needs a JDK 11+ on PATH (without one it says so and exits 0 only with --skip-no-java). The pinned
# jar comes from scripts/tlc-fetch.sh unless TLA2TOOLS names one. Not run by PR CI.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

quick=0 skip_no_java=0
for a in "$@"; do
  case $a in
    --quick) quick=1 ;;
    --skip-no-java) skip_no_java=1 ;;
    *)
      echo "usage: $0 [--quick] [--skip-no-java]" >&2
      exit 2
      ;;
  esac
done

if ! command -v java >/dev/null; then
  echo "check-broker-lease: java is not on PATH; a JDK 11+ is needed for TLC" >&2
  ((skip_no_java)) && exit 0
  exit 1
fi
jar=${TLA2TOOLS:-$(scripts/tlc-fetch.sh)} || exit 1
meta=$(mktemp -d "${TMPDIR:-/tmp}/tlc-XXXXXX")
trap 'rm -rf "$meta"' EXIT

fail=0
# config, expected exit code, what it shows
run() {
  local cfg=$1 want=$2 what=$3 rc=0 log
  log=$meta/$cfg.log
  (cd docs/specs && java -XX:+UseParallelGC -cp "$jar" tlc2.TLC -deadlock -noGenerateSpecTE \
    -workers auto -metadir "$meta/$cfg" -config "$cfg" BrokerLease.tla) >"$log" 2>&1 || rc=$?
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
((quick)) || run BrokerLeaseLiveness.cfg 0 "ReleasedIfMaintainerRecovers"
exit $fail
