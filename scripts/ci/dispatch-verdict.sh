#!/usr/bin/env bash
# needs: jq
# The verdicts of a dispatched ci.yml run (workflow_dispatch or repository_dispatch with `jobs` and
# `ref`), for the two jobs that report it:
#
#   dispatch-verdict.sh ci-ok    exit 0 only when the run was the whole workflow at its own commit
#                                (jobs empty or `all`, ref empty or the run's SHA): `ci-ok` is the
#                                required check and sits on that commit, so a partial run, or one
#                                that checked out another ref, must not turn it green
#   dispatch-verdict.sh result   exit 0 when every job asked for ran and passed: names an unknown job
#                                id and fails a run that matched no job
#
# Env: DISPATCH_JOBS, DISPATCH_REF, GITHUB_SHA, NEEDS_JSON (`toJSON(needs)`, result mode).
set -uo pipefail
# The job ids of ci.yml that take part in `jobs` (scripts/ci/test-dispatch.sh checks the list
# against the workflow).
known="checks linux linux-tls-off linux-coverage ondevice-android kvm-arm64-smoke mac-cross-lint lint-test lint-intel emu-release mac-runner-queue"
jobs=${DISPATCH_JOBS:-all}
[[ $jobs == all ]] || jobs=${jobs// /}

case "${1:-}" in
  ci-ok)
    ref=${DISPATCH_REF:-}
    if [[ $jobs == all && (-z $ref || $ref == "${GITHUB_SHA:-}") ]]; then exit 0; fi
    echo "::error::a dispatch of jobs=$jobs ref=${ref:-the default} is not the whole workflow at this commit, so it cannot pass ci-ok; see the dispatch-result job for its verdict"
    exit 1
    ;;
  result)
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
    ;;
  *)
    echo "usage: dispatch-verdict.sh ci-ok|result" >&2
    exit 2
    ;;
esac
