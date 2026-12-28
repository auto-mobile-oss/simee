#!/usr/bin/env bash
# Picks a runner for the one macOS job, `lint-test`, of a pull request or the nightly run (ci.yml's
# `mac-route`) or of a push to main (post-merge-mac.yml's `route`, #4220: no MAC_QUEUE_READ_TOKEN, so a
# push takes a Mac only when one is idle now): the owner's Mac (runners labeled
# `simee-mac`) or a GitHub-hosted `macos-26`. docs/development.md "Self-hosted
# macOS runners".
#
# CI's `mac-route` job runs the base branch's copy of this script (checked out alone, from the
# base commit), in a job that runs none of the pull request's code, and only when the workflow's
# own expression says the run may use the Mac (SIMEE_MAC_POOL_ENABLED is `true`, a pull request
# from a branch of this repository, opened, pushed and started by the owner); that job's `mac_*`
# outputs, which the jobs' `runs-on` read, apply that expression again. So a pull request can't
# route itself to the Mac, and this script can only narrow the route: anything but `self-hosted`
# (an empty output included) means hosted. A change to this script takes effect once it is on
# main.
#
# A runner is free when, with SIMEE_MAC_RUNNER_READ_TOKEN (fine-grained, Administration: read),
# a `simee-mac` runner is online and idle. When every online one is busy the job waits for the Mac
# unless the wait would cost as much as hosted: a job there takes about 7.5 minutes (measured) and
# on hosted `macos-26` about 38 including its cold caches, so it waits while
# waiting / online * MAC_POOL_JOB_MINUTES (the queue ahead) plus MAC_POOL_JOB_MINUTES (its own run)
# stays under MAC_POOL_HOSTED_MINUTES. With
# MAC_QUEUE_READ_TOKEN (the run's token, Actions: read) it counts the `simee-mac` jobs queued in
# this workflow's running pull request runs. Without the token the job is hosted, as it is for a
# token whose API call fails or an unreadable answer, and with no runner online: a sleeping Mac
# never holds a run.
#
# Usage: bash scripts/ci/mac-pool-routing.sh
# Env:   SIMEE_MAC_POOL_ENABLED and ELIGIBLE (both `true`, or every job is hosted: a second check
#        of the workflow's expression), SIMEE_MAC_RUNNER_READ_TOKEN; GITHUB_REPOSITORY,
#        GITHUB_OUTPUT, GITHUB_STEP_SUMMARY (Actions); MAC_POOL_LABEL (default simee-mac);
#        MAC_POOL_ROUTING_TIMEOUT_SECONDS (default 30); MAC_QUEUE_READ_TOKEN, GITHUB_RUN_ID,
#        MAC_POOL_WORKFLOW (default ci.yml), MAC_POOL_JOB_MINUTES (default 7.5, one decimal at
#        most: a job's time on the Mac), MAC_POOL_HOSTED_MINUTES (default 38: a job's time on
#        hosted; a job time at or over it never waits), MAC_POOL_MAX_RUNS_SCANNED (default 30).
# Outputs (stdout and GITHUB_OUTPUT): lint_test=<self-hosted|hosted>, written at the end.
set -euo pipefail

label="${MAC_POOL_LABEL:-simee-mac}"
timeout_seconds="${MAC_POOL_ROUTING_TIMEOUT_SECONDS:-30}"
job_minutes="${MAC_POOL_JOB_MINUTES:-7.5}"
hosted_minutes="${MAC_POOL_HOSTED_MINUTES:-38}"
max_runs="${MAC_POOL_MAX_RUNS_SCANNED:-30}"
workflow="${MAC_POOL_WORKFLOW:-ci.yml}"
jobs=(lint_test)

summary() {
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n' "$@" >>"$GITHUB_STEP_SUMMARY"
  fi
}

# All outputs at once, so a step that fails midway leaves none (hosted) rather than some.
emit() { # key=value...
  printf '%s\n' "$@"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    printf '%s\n' "$@" >>"$GITHUB_OUTPUT"
  fi
}

# Every job hosted, for one reason.
all_hosted() {
  echo "mac pool: every macOS job hosted: $1"
  summary '## Mac pool routing' '' "Every macOS job runs on hosted \`macos-26\`: $1"
  local out=() job
  for job in "${jobs[@]}"; do
    out+=("$job=hosted")
  done
  emit "${out[@]}"
  exit 0
}

[[ ${SIMEE_MAC_POOL_ENABLED:-} == true ]] || all_hosted 'the SIMEE_MAC_POOL_ENABLED variable is not "true".'
[[ ${ELIGIBLE:-} == true ]] || all_hosted 'only the owner'\''s same-repository pull requests use the self-hosted runners (pushes to main, forks and other authors run hosted).'

# No token, no route: without seeing the runners a job could wait on a Mac that is asleep or off.
[[ -n ${SIMEE_MAC_RUNNER_READ_TOKEN:-} ]] || all_hosted 'there is no SIMEE_MAC_RUNNER_READ_TOKEN secret, so the runners could not be listed.'

[[ -n ${GITHUB_REPOSITORY:-} ]] || all_hosted 'GITHUB_REPOSITORY is not set, so the runners could not be listed.'
[[ $timeout_seconds =~ ^[1-9][0-9]*$ ]] || all_hosted 'MAC_POOL_ROUTING_TIMEOUT_SECONDS is not a positive integer.'
[[ $job_minutes =~ ^[0-9]+(\.[0-9])?$ ]] || all_hosted 'MAC_POOL_JOB_MINUTES is not a number of minutes (one decimal at most).'
[[ $hosted_minutes =~ ^[0-9]+(\.[0-9])?$ ]] || all_hosted 'MAC_POOL_HOSTED_MINUTES is not a number of minutes (one decimal at most).'
[[ $max_runs =~ ^[1-9][0-9]*$ ]] || all_hosted 'MAC_POOL_MAX_RUNS_SCANNED is not a positive integer.'
[[ $workflow =~ ^[A-Za-z0-9._-]+$ ]] || all_hosted 'MAC_POOL_WORKFLOW is not a workflow file name.'
for command in gh jq timeout; do
  command -v "$command" >/dev/null 2>&1 || all_hosted "$command is not installed, so the runners could not be listed."
done
# timeout owns only this gh child.
if ! response="$(GH_TOKEN="$SIMEE_MAC_RUNNER_READ_TOKEN" timeout --foreground --signal=KILL \
  "${timeout_seconds}s" gh api --paginate "/repos/$GITHUB_REPOSITORY/actions/runners?per_page=100" 2>/dev/null)"; then
  printf '::warning title=Mac pool routing::%s\n' 'Listing the runners failed or timed out (can SIMEE_MAC_RUNNER_READ_TOKEN read repository runners?); every macOS job runs hosted.'
  all_hosted 'listing the runners failed or timed out.'
fi
# --paginate prints one object per page: check every page and runner. Prints the idle and the
# online count.
if ! counts="$(jq -e -r -s --arg want "$label" '
  if length > 0 and all(.[]; type == "object" and (.runners | type == "array")) then
    [.[].runners[] | if type == "object" and (.status | type == "string") and
      (.busy | type == "boolean") and (.labels | type == "array") and
      all(.labels[]; (.name | type == "string"))
      then select(([.labels[].name] | index($want)) != null and .status == "online")
      else error("invalid runner") end]
    | "\([.[] | select(.busy | not)] | length) \(length)"
  else error("invalid runners response") end' <<<"$response" 2>/dev/null)"; then
  printf '::warning title=Mac pool routing::%s\n' 'The runners API answered something unreadable; every macOS job runs hosted.'
  all_hosted 'the runners API answered something unreadable.'
fi
read -r free online <<<"$counts"

# How many `simee-mac` jobs are queued in this workflow's unfinished pull request runs (this run's
# left out), counting no further than $1. A run with a queued job is `queued`, not `in_progress`,
# and in a busy hour the queued runs are older than the newest 30 of any status, so each status is
# listed on its own and the lists merged. Prints the count; fails on a failed call or an
# unreadable answer.
waiting_jobs() { # limit
  local limit=$1 runs="" status page run jobs n count=0
  for status in queued in_progress; do
    page="$(GH_TOKEN="$MAC_QUEUE_READ_TOKEN" timeout --foreground --signal=KILL "${timeout_seconds}s" \
      gh api "/repos/$GITHUB_REPOSITORY/actions/workflows/$workflow/runs?status=$status&event=pull_request&per_page=$max_runs" 2>/dev/null)" || return 1
    page="$(jq -r --arg self "${GITHUB_RUN_ID:-}" '
      if type == "object" and (.workflow_runs | type == "array") then
        .workflow_runs[] | if type == "object" and (.id | type == "number") then .id else error("invalid run") end
        | select((. | tostring) != $self)
      else error("invalid runs response") end' <<<"$page" 2>/dev/null)" || return 1
    runs+="$page"$'\n'
  done
  runs="$(awk 'NF && !seen[$0]++' <<<"$runs")"
  for run in $runs; do
    jobs="$(GH_TOKEN="$MAC_QUEUE_READ_TOKEN" timeout --foreground --signal=KILL "${timeout_seconds}s" \
      gh api "/repos/$GITHUB_REPOSITORY/actions/runs/$run/jobs?filter=latest&per_page=100" 2>/dev/null)" || return 1
    n="$(jq -e --arg want "$label" '
      if type == "object" and (.jobs | type == "array") then
        [.jobs[] | if type == "object" and (.status | type == "string") and (.labels | type == "array")
          then select((.status == "queued" or .status == "waiting" or .status == "pending") and (.labels | index($want)) != null)
          else error("invalid job") end] | length
      else error("invalid jobs response") end' <<<"$jobs" 2>/dev/null)" || return 1
    count=$((count + n))
    ((count < limit)) || break
  done
  echo "$count"
}

# Tenths of a minute, so the estimate stays integer arithmetic.
tenths() { # minutes
  local whole=${1%%.*} frac=0
  [[ $1 == *.* ]] && frac=${1#*.}
  echo $((10#$whole * 10 + 10#$frac))
}
job_t=$(tenths "$job_minutes")
hosted_t=$(tenths "$hosted_minutes")

source="$free idle of $online online \`$label\` runner(s)"
if ((free >= 1)); then
  lint_test=self-hosted
elif ((online >= 1 && job_t > 0 && job_t < hosted_t)) && [[ -n ${MAC_QUEUE_READ_TOKEN:-} ]]; then
  # Hosted once waiting * job + online * job >= hosted * online, that is from
  # ceil((hosted - job) * online / job) jobs in the queue on. Counting stops there.
  limit=$((((hosted_t - job_t) * online + job_t - 1) / job_t))
  if waiting="$(waiting_jobs "$limit")"; then
    source="$source, $waiting job(s) already waiting for one (at most $limit wait: $job_minutes min a job here, $hosted_minutes on hosted)"
    if ((waiting < limit)); then lint_test=self-hosted; else lint_test=hosted; fi
  else
    printf '::warning title=Mac pool routing::%s\n' 'Counting the jobs waiting for a Mac failed or timed out (can MAC_QUEUE_READ_TOKEN read Actions?); lint-test runs hosted.'
    source="$source, and the jobs waiting for one could not be counted"
    lint_test=hosted
  fi
else
  lint_test=hosted
fi

echo "mac pool: $source"
summary '## Mac pool routing' '' "$source." '' '| Job | Route |' '| --- | ----- |' \
  "| \`lint-test\` | $lint_test |"
emit "lint_test=$lint_test"
