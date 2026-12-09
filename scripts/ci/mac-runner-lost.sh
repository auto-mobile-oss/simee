#!/usr/bin/env bash
# Advisory: says when a job of this run that ran on a simee-mac runner ended because the runner
# went away (stopped, restarted or offline) rather than because a step failed: the job failed or
# was cancelled with no failed step, which also leaves no log (#1662). It warns and writes the job
# summary, never cancels anything and always exits 0, so it can't block a merge. CI's
# `ci-ok` job runs it as a step on ubuntu-latest once the macOS jobs are done (gh and jq).
# docs/development.md "Self-hosted macOS runners".
#
# A run someone cancelled cancels its hosted jobs too, so when any job that didn't run on a
# self-hosted runner was cancelled, nothing is reported.
#
# Usage: bash scripts/ci/mac-runner-lost.sh
# Env:   GH_TOKEN (actions: read), GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT,
#        GITHUB_STEP_SUMMARY.
set -euo pipefail

give_up() {
  echo "::warning title=Self-hosted Mac runner::$1; the jobs were not checked."
  exit 0
}

[[ -n ${GITHUB_REPOSITORY:-} && -n ${GITHUB_RUN_ID:-} && -n ${GH_TOKEN:-} ]] || give_up 'GITHUB_REPOSITORY, GITHUB_RUN_ID or GH_TOKEN is not set'
for command in gh jq; do
  command -v "$command" >/dev/null 2>&1 || give_up "$command is not installed"
done

endpoint="/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/attempts/${GITHUB_RUN_ATTEMPT:-1}/jobs?per_page=100"
remedy='The runner was probably stopped while the job ran, so there is no log. Rerun the job. Stop a runner only when it is idle (docs/development.md "Self-hosted macOS runners", "Stopping a runner").'

response="$(gh api --paginate "$endpoint" 2>/dev/null)" || give_up 'the jobs API did not answer'
lost="$(jq -r -s '
  if length > 0 and all(.[]; (.jobs | type == "array")) then
    [.[].jobs[]] as $jobs |
    ($jobs | map(select(((.labels // []) | index("self-hosted")) == null and .conclusion == "cancelled")) | length) as $hosted_cancelled |
    if $hosted_cancelled > 0 then empty else
      $jobs[] | select(((.runner_name // "") | startswith("simee-mac")) and
        (.conclusion == "failure" or .conclusion == "cancelled") and
        (((.steps // []) | map(select(.conclusion == "failure")) | length) == 0)) |
      "\(.name | gsub("[\r\n]"; " ")) on \(.runner_name | gsub("[\r\n]"; " ")) ended \(.conclusion) with no failed step"
    end
  else error("invalid jobs response") end' <<<"$response" 2>/dev/null)" || give_up 'the jobs API answered something unreadable'

[[ -n $lost ]] || {
  echo 'No self-hosted job of this run ended without a failed step.'
  exit 0
}
while IFS= read -r job; do
  message="$job. $remedy"
  # Escape workflow-command data so a job name can't inject an annotation.
  escaped="${message//%/%25}"
  printf '::warning title=Self-hosted Mac runner::%s\n' "$escaped"
  if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then
    printf '%s\n' "$message" >>"$GITHUB_STEP_SUMMARY"
  fi
done <<<"$lost"
exit 0
