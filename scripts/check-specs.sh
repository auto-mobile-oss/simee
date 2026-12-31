#!/usr/bin/env bash
# Model-checks docs/specs with tlala (#2286, #2792, #5163): every config, each with the outcome
# docs/specs/README.md lists. A config that should pass must pass; a seeded-gap config must fail
# with the stated exit code (12 invariant, 13 property) and name what it violates, so a spec that
# stops finding its gap fails here too.
#
#   scripts/check-specs.sh [SPEC...]     # BrokerLease, VcpuLifecycle, ObserveDiff, NativeStub; all by default
#
# The pinned binary comes from scripts/tlala-fetch.sh unless TLALA names one.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1

for spec in "$@"; do
  if [[ ! -f docs/specs/$spec.tla ]]; then
    echo "usage: $0 [SPEC...]: no docs/specs/$spec.tla" >&2
    exit 2
  fi
done
only=" $* "

tlala=${TLALA:-$(scripts/tlala-fetch.sh)} || exit 1
logs=$(mktemp -d "${TMPDIR:-/tmp}/simee-tlala-XXXXXX")
trap 'rm -rf "$logs"' EXIT

fail=0
listed=" "
# spec, config, expected exit code, what a failure must name (- for none), what it shows
run() {
  local spec=$1 cfg=$2.cfg want=$3 names=$4 what=$5 rc=0 log start=$SECONDS
  listed+="$cfg "
  [[ $only == "  " || $only == *" $spec "* ]] || return 0
  log=$logs/$cfg.log
  "$tlala" check "docs/specs/$spec.tla" --config "docs/specs/$cfg" --no-deadlock >"$log" 2>&1 || rc=$?
  if ((rc != want)); then
    echo "FAIL $cfg: exit $rc, expected $want ($what); log follows" >&2
  elif [[ $names != - ]] && ! grep -q "$names" "$log"; then
    echo "FAIL $cfg: exit $rc, but $names isn't what it violates ($what); log follows" >&2
  else
    echo "ok   $cfg (exit $rc, $((SECONDS - start)) s): $what; $(grep -i 'distinct' "$log" | tail -1)"
    return 0
  fi
  tail -30 "$log" >&2
  fail=1
}

run BrokerLease BrokerLease 0 - "safety, the design as written"
run BrokerLease BrokerLeaseAcquireNoLock 12 NoForeignWrite "a plain acquire takes no lock (finding 1)"
run BrokerLease BrokerLeaseRevertNoLock 12 RevertComplete "the revert takes no lock (finding 3)"
run BrokerLease BrokerLeaseNoResumeBudget 13 - "EventuallyReleased violated (finding 2)"
run BrokerLease BrokerLeaseLiveness 0 - "ReleasedIfMaintainerRecovers"
run VcpuLifecycle VcpuLifecycle 0 - "KVM and Hypervisor.framework"
run VcpuLifecycle VcpuLifecycleRepeat 0 - "WHPX"
run VcpuLifecycle VcpuLifecycleNoCleanup 12 AllJoined "a failed spawn leaves threads behind (#3857)"
run VcpuLifecycle VcpuLifecycleKickOnce 13 - "StopTerminates violated: the one kick is lost"
run VcpuLifecycle VcpuLifecycleRegisterLate 13 - "StopTerminates violated: checked before registering"
run ObserveDiff ObserveDiff 0 - "safety, the code"
run ObserveDiff ObserveDiffLiveness 0 - "Converges"
run ObserveDiff ObserveDiffSameEpoch 0 - "positions alone keep clients right"
run ObserveDiff ObserveDiffResetInReach 12 NeverRefused "the client's epoch check catches it"
run ObserveDiff ObserveDiffEpochAlone 0 - "and that check alone keeps clients right"
run ObserveDiff ObserveDiffNoEpoch 12 ClientCorrect "nothing catches it"
run ObserveDiff ObserveDiffCarryLate 12 NeverRefused "a diff ahead of the carry it leads from"
run NativeStub NativeStub 0 - "safety, the design as written"
run NativeStub NativeStubLiveness 0 - "calls return, the board is heard, dropped stubs end"
run NativeStub NativeStubKickByLook 0 - "the periodic look alone finds the board's request"
run NativeStub NativeStubKickLost 13 - "BoardIsHeard violated: nothing kicks the thread again"
run NativeStub NativeStubTrustMailbox 12 StoppedIsStopped "a stop taken from a mailbox word"
run NativeStub NativeStubResumeEarly 12 TracesItsOwn "a thread resumed before the mailboxes are read"
run NativeStub NativeStubEndOnTimeout 0 - "a request's time limit ends the stub"
run NativeStub NativeStubLateAnswer 12 DoneMeansDone "open: a late acknowledgement answers the next request"
run NativeStub NativeStubForkGivenUp 13 - "open: a fork given up before the child said its ID"

for cfg in docs/specs/*.cfg; do
  if [[ $listed != *" ${cfg##*/} "* ]]; then
    echo "FAIL $cfg: no expected result in $0" >&2
    fail=1
  fi
done
exit "$fail"
