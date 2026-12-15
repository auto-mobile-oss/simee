#!/usr/bin/env bash
# needs: jq
# The verdict of a dispatched ci.yml run (`ci-dispatch.yml` calls ci.yml with `jobs` and `ref`): its
# `ci-ok` job runs this. Exit 0 when every job asked for ran and passed: a skipped job that wasn't
# asked for is fine, so `linux` alone can pass. It names an unknown job id and fails a run that
# matched no job. (The job is `dispatch-ci / ci-ok`; the required check `ci-ok` is never written
# by a dispatch.)
#
# Env: DISPATCH_JOBS, NEEDS_JSON (`toJSON(needs)`).
set -uo pipefail
# The job ids of ci.yml that take part in `jobs` and are in `ci-ok`'s needs (scripts/ci/test-dispatch.sh
# checks the list against the workflow). `mac-runner-queue` also tests `jobs`, but `ci-ok` doesn't wait
# for it, so a dispatch of it alone would be judged to have run no job.
known="checks linux linux-tls-off linux-coverage ondevice-android kvm-arm64-smoke mac-cross-lint wasm lint-test lint-intel emu-release"
jobs=${DISPATCH_JOBS:-all}
[[ $jobs == all ]] || jobs=${jobs// /}

if [[ $jobs != all ]]; then
  IFS=, read -ra ids <<<"$jobs"
  for id in "${ids[@]}"; do
    [[ " $known " == *" $id "* ]] || {
      echo "::error::unknown job id '$id'; the jobs of ci.yml are: $known"
      exit 1
    }
  done
fi
needs=${NEEDS_JSON:-\{\}}
# plan and mac-route always run, so they don't show that a job was asked for.
ran=$(jq -r '[to_entries[] | select(.key != "plan" and .key != "mac-route" and .value.result != "skipped")] | length' <<<"$needs")
if [[ $ran = 0 ]]; then
  echo "::error::the dispatch (jobs: $jobs) ran no job: the ones it names were skipped"
  exit 1
fi
bad=$(jq -r '[to_entries[] | select(.value.result == "failure" or .value.result == "cancelled") | .key] | join(", ")' <<<"$needs")
if [[ -n $bad ]]; then
  echo "::error::failed or cancelled: $bad"
  exit 1
fi
echo "ok: $ran job(s) ran, none failed"
