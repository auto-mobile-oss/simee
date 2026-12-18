#!/usr/bin/env bash
# Spreads a pull request's Linux jobs over three pools so none queues: the Fly runners
# (`simee-fly`, a warm `target`), Namespace's 8 vCPU runners (`nscloud-*`, cold but twice a hosted
# runner's cores) and GitHub's hosted runners (no limit that matters here). docs/development.md
# "Namespace runners".
#
# It counts the jobs already queued or running on each pool in this workflow's unfinished pull
# request runs (this run's left out), then fills the free places:
#   - `linux` on Fly while a Fly runner is free, else on Namespace while a place is free, else hosted;
#   - then the lint jobs on Namespace in the order they gain most (measured on PR 4402), each hosted
#     once Namespace is full.
# Namespace's places are SIMEE_NS_POOL_SLOTS (the trial plan runs 4 of these machines at once);
# Fly's are SIMEE_FLY_POOL_SLOTS (its 4 machines). Two runs routed at the same moment can both
# take the last place: one job then queues behind the other, as before this script.
#
# CI's `mac-route` job runs the base branch's copy, as it does mac-pool-routing.sh, and the jobs'
# `runs-on` apply the eligibility expression again, so this script can only narrow a route. Any
# failure (no token, a failed or unreadable API answer) routes every job hosted except `linux`,
# which keeps its earlier route (Fly when that pool is on).
#
# Usage: bash scripts/ci/linux-pool-routing.sh
# Env:   SIMEE_NS_POOL_ENABLED, SIMEE_FLY_POOL_ENABLED (`true` to use the pool), ELIGIBLE (`true`:
#        the workflow's owner-only expression held), QUEUE_READ_TOKEN (Actions: read),
#        GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_OUTPUT, GITHUB_STEP_SUMMARY; SIMEE_NS_POOL_SLOTS
#        (default 4), SIMEE_FLY_POOL_SLOTS (default 4), LINUX_POOL_WORKFLOW (default ci.yml),
#        LINUX_POOL_MAX_RUNS_SCANNED (default 30), LINUX_POOL_ROUTING_TIMEOUT_SECONDS (default 30).
# Outputs: linux_pool=<fly|ns|hosted|> (empty: the earlier route) and ns_jobs=<,job,job,> (the
#          lint jobs that run on Namespace), written once at the end.
set -euo pipefail

ns_slots="${SIMEE_NS_POOL_SLOTS:-4}"
fly_slots="${SIMEE_FLY_POOL_SLOTS:-4}"
workflow="${LINUX_POOL_WORKFLOW:-ci.yml}"
max_runs="${LINUX_POOL_MAX_RUNS_SCANNED:-30}"
timeout_seconds="${LINUX_POOL_ROUTING_TIMEOUT_SECONDS:-30}"
# Best gain first: hosted seconds against Namespace's on PR 4402's runs.
lint_jobs=(mac-cross-lint linux-lint kvm-arm64-smoke linux-tls-off windows-cross-lint)

summary() {
  if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then printf '%s\n' "$@" >>"$GITHUB_STEP_SUMMARY"; fi
}
emit() {
  printf '%s\n' "$@"
  if [[ -n ${GITHUB_OUTPUT:-} ]]; then printf '%s\n' "$@" >>"$GITHUB_OUTPUT"; fi
}
fallback() { # reason
  echo "linux pools: $1"
  summary '## Linux pool routing' '' "Earlier routes (\`linux\` on Fly when that pool is on, the rest hosted): $1"
  emit "linux_pool=" "ns_jobs=,"
  exit 0
}

[[ ${ELIGIBLE:-} == true ]] || fallback 'only the owner'\''s same-repository pull requests use these pools.'
[[ -n ${QUEUE_READ_TOKEN:-} && -n ${GITHUB_REPOSITORY:-} ]] || fallback 'no token or repository to count the busy runners with.'
for n in "$ns_slots" "$fly_slots" "$max_runs" "$timeout_seconds"; do
  [[ $n =~ ^[0-9]+$ ]] || fallback "\`$n\` is not a count."
done
[[ $workflow =~ ^[A-Za-z0-9._-]+$ ]] || fallback 'LINUX_POOL_WORKFLOW is not a workflow file name.'
[[ ${SIMEE_NS_POOL_ENABLED:-} == true ]] || ns_slots=0
[[ ${SIMEE_FLY_POOL_ENABLED:-} == true ]] || fly_slots=0
for command in gh jq timeout; do
  command -v "$command" >/dev/null 2>&1 || fallback "$command is not installed."
done

api() { # path
  GH_TOKEN="$QUEUE_READ_TOKEN" timeout --foreground --signal=KILL "${timeout_seconds}s" gh api "$1" 2>/dev/null
}

# The unfinished pull request runs of this workflow, this one left out.
runs=""
for status in queued in_progress; do
  page="$(api "/repos/$GITHUB_REPOSITORY/actions/workflows/$workflow/runs?status=$status&event=pull_request&per_page=$max_runs")" ||
    fallback 'listing the running pull request runs failed.'
  page="$(jq -r --arg self "${GITHUB_RUN_ID:-}" '
    if type == "object" and (.workflow_runs | type == "array") then
      .workflow_runs[] | if type == "object" and (.id | type == "number") then .id else error("invalid run") end
      | select((. | tostring) != $self)
    else error("invalid runs response") end' <<<"$page" 2>/dev/null)" || fallback 'the runs API answered something unreadable.'
  runs+="$page"$'\n'
done
runs="$(awk 'NF && !seen[$0]++' <<<"$runs")"

# Jobs queued or running on each pool: Namespace by its `nscloud-` labels, Fly by `simee-fly`.
ns_busy=0
fly_busy=0
for run in $runs; do
  jobs="$(api "/repos/$GITHUB_REPOSITORY/actions/runs/$run/jobs?filter=latest&per_page=100")" ||
    fallback 'listing a run'\''s jobs failed.'
  counts="$(jq -e -r '
    if type == "object" and (.jobs | type == "array") then
      [.jobs[] | if type == "object" and (.status | type == "string") and (.labels | type == "array")
        then select(.status == "queued" or .status == "in_progress" or .status == "waiting" or .status == "pending")
        else error("invalid job") end]
      | "\([.[] | select(any(.labels[]; startswith("nscloud-")))] | length) \([.[] | select(.labels | index("simee-fly"))] | length)"
    else error("invalid jobs response") end' <<<"$jobs" 2>/dev/null)" || fallback 'the jobs API answered something unreadable.'
  read -r n f <<<"$counts"
  ns_busy=$((ns_busy + n))
  fly_busy=$((fly_busy + f))
done

ns_free=$((ns_slots > ns_busy ? ns_slots - ns_busy : 0))
fly_free=$((fly_slots > fly_busy ? fly_slots - fly_busy : 0))
source="Namespace $ns_busy busy of $ns_slots, Fly $fly_busy busy of $fly_slots"

if ((fly_free > 0)); then
  linux_pool=fly
elif ((ns_free > 0)); then
  linux_pool=ns
  ns_free=$((ns_free - 1))
else
  linux_pool=hosted
fi
rows=("| \`linux\` | $linux_pool |")
ns_jobs=","
for job in "${lint_jobs[@]}"; do
  if ((ns_free > 0)); then
    ns_jobs+="$job,"
    ns_free=$((ns_free - 1))
    rows+=("| \`$job\` | ns |")
  else
    rows+=("| \`$job\` | hosted |")
  fi
done

echo "linux pools: $source"
summary '## Linux pool routing' '' "$source." '' '| Job | Pool |' '| --- | ---- |' "${rows[@]}"
emit "linux_pool=$linux_pool" "ns_jobs=$ns_jobs"
