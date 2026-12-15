#!/usr/bin/env bash
# Model-checks docs/specs with TLC: every config, each with the outcome docs/specs/README.md
# lists. A config that should pass must pass; a seeded-gap config must fail with the stated
# exit code (12 invariant, 13 property), so a spec that stops finding its gap fails here too.
#
#   TLA2TOOLS=/path/to/tla2tools.jar scripts/check-specs.sh [--quick]
#
# --quick skips the two liveness configs of the observe protocol (about 40 s). Needs a JDK 11+
# and TLC 2026.12 or newer (v1.8.0 or later: `-noGenerateSpecTE`).
set -uo pipefail
cd "$(dirname "$0")/../docs/specs" || exit 1

jar=${TLA2TOOLS:-tla2tools.jar}
if [[ ! -f $jar ]]; then
  echo "check-specs: no TLC at '$jar'; set TLA2TOOLS to tla2tools.jar from https://github.com/tlaplus/tlaplus/releases (v1.8.0 or later)" >&2
  exit 2
fi
quick=0
[[ ${1:-} == --quick ]] && quick=1

# module config expected-exit
runs=(
  "BrokerLease BrokerLease 0"
  "BrokerLease BrokerLeaseLiveness 0"
  "BrokerLease BrokerLeaseNoResumeBudget 13"
  "BrokerLease BrokerLeaseAcquireNoLock 12"
  "BrokerLease BrokerLeaseRevertNoLock 12"
  "VcpuLifecycle VcpuLifecycle 0"
  "VcpuLifecycle VcpuLifecycleLiveness 0"
  "VcpuLifecycle VcpuLifecycleNoCleanup 12"
  "VcpuLifecycle VcpuLifecycleKickOnce 13"
  "ObserveDiff ObserveDiff 0"
  "ObserveDiff ObserveDiffLiveness 0"
  "ObserveDiff ObserveDiffNoEpoch 12"
)
meta=$(mktemp -d)
trap 'rm -rf "$meta"' EXIT
failed=0
for run in "${runs[@]}"; do
  read -r module config want <<<"$run"
  if ((quick)) && [[ $config == ObserveDiffLiveness || $config == BrokerLeaseLiveness ]]; then
    printf 'specs: %-32s skipped (--quick)\n' "$config"
    continue
  fi
  start=$SECONDS
  java -XX:+UseParallelGC -cp "$jar" tlc2.TLC -deadlock -noGenerateSpecTE -workers auto \
    -metadir "$meta" -config "$config.cfg" "$module.tla" >"$meta/out.txt" 2>&1
  got=$?
  if [[ $got == "$want" ]]; then
    printf 'specs: %-32s ok (exit %s, %ss)\n' "$config" "$got" $((SECONDS - start))
  else
    printf 'specs: %-32s FAILED: exit %s, expected %s\n' "$config" "$got" "$want"
    tail -n 25 "$meta/out.txt"
    failed=1
  fi
done
exit "$failed"
