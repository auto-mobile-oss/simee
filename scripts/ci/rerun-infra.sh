#!/usr/bin/env bash
# needs: gh, jq
# Reruns the failed jobs of a red run once when only the runner failed, never a real failure
# (#4290). `rerun-infra.yml` calls it on `workflow_run`. A failed job is the runner's fault when
#   - it ran no step, or no step of it failed (the runner was lost or shut down);
#   - the runner reported a shutdown or lost connection in the job's annotations; or
#   - every step of it that failed is a setup step of ours (SETUP_STEPS) and its log has a
#     network-shaped error (NETWORK_ERRORS);
# and the aggregate `ci-ok` needs no such cause of its own: it counts when every other failed job
# does. One failed job that ran a test, lint or build step and failed it makes the run real, and
# nothing is rerun. Only attempt 1 is rerun, so no run is rerun twice.
#
# Each failed job gets one summary line (stdout): run, job, runner name and labels, queue wait,
# and the reason matched or the refusal. The lines are the evidence for runner issues
# (#2877, #3232, #3952): `grep '^rerun-infra:'` of a week's summaries, counted by label.
#
# Usage: bash scripts/ci/rerun-infra.sh
# Env:   GH_TOKEN (actions: write), GITHUB_REPOSITORY, RERUN_RUN_ID, RERUN_DRY_RUN (non-empty:
#        decide and say so, rerun nothing).
set -euo pipefail

# Setup steps of ours, by exact step name (ERE, whole name). A failure there is the runner's or the
# network's unless the log says otherwise.
SETUP_STEPS='Set up job|Initialize containers|Run actions/checkout@.*|Run Swatinem/rust-cache@.*|Run taiki-e/install-action@.*|Run tinkworks/ci-setup@.*|Run \./\.github/actions/(rust-toolchain|mold|enable-kvm|self-hosted-mac)|Install .*|Workspace crates. mtimes'
# What a download or connection that failed says in a log (ERE, case-insensitive).
NETWORK_ERRORS='timed out|timeout|connection (reset|refused|closed)|could not resolve|couldn.t resolve|temporary failure|name resolution|failed to connect|unable to access|early eof|rpc failed|tls (handshake|connection)|ssl_connect|ECONNRESET|ETIMEDOUT|EAI_AGAIN|HTTP/[0-9.]+ 50[0-9]|error: 50[0-9]|status (code )?50[0-9]|Hash Sum mismatch|Failed to fetch|Temporary failure'
# What the runner says in a job's annotations when it, not the code, failed.
RUNNER_ANNOTATIONS='runner has received a shutdown signal|lost communication with the server|runner (is|has been) (offline|lost)|operation was canceled|no space left on device'

say() { printf 'rerun-infra: %s\n' "$*"; }

[[ -n ${GITHUB_REPOSITORY:-} && -n ${RERUN_RUN_ID:-} ]] || {
  say 'GITHUB_REPOSITORY or RERUN_RUN_ID is not set'
  exit 1
}
[[ $RERUN_RUN_ID =~ ^[0-9]+$ ]] || {
  say "run id '$RERUN_RUN_ID' is not a number"
  exit 1
}
repo=$GITHUB_REPOSITORY
run=$(gh api "/repos/$repo/actions/runs/$RERUN_RUN_ID")
attempt=$(jq -r '.run_attempt // 1' <<<"$run")
conclusion=$(jq -r '.conclusion // ""' <<<"$run")
name=$(jq -r '.name // "run"' <<<"$run" | tr -d '\r\n')
tag="run $RERUN_RUN_ID ($name)"

if [[ $conclusion != failure ]]; then
  say "$tag: concluded '$conclusion', not a failure; not rerun."
  exit 0
fi
if [[ $attempt != 1 ]]; then
  say "$tag: attempt $attempt, already rerun once; not rerun."
  exit 0
fi

jobs=$(gh api --paginate "/repos/$repo/actions/runs/$RERUN_RUN_ID/attempts/$attempt/jobs?per_page=100" | jq -s '[.[].jobs[]]')
failed=$(jq -c '.[] | select(.conclusion == "failure" or .conclusion == "cancelled")' <<<"$jobs")
if [[ -z $failed ]]; then
  say "$tag: no failed job; not rerun."
  exit 0
fi

# job_facts JOB: "runner name | labels | queue wait" for the summary line.
job_facts() {
  jq -r '
    def secs($a; $b): if $a and $b then (($b | fromdate) - ($a | fromdate)) else null end;
    "\(.runner_name // "none" | gsub("[\r\n|]"; " ")) | \((.labels // []) | join(",") | gsub("[\r\n|]"; " ")) | " +
    ((secs(.created_at; .started_at)) as $w | if $w == null then "queue ?" else "queue \($w)s" end)' <<<"$1"
}

# classify JOB: prints the reason when the job failed for the runner's sake, nothing otherwise
# (the second line of output then says why not).
classify() {
  local job=$1 id steps_failed
  id=$(jq -r '.id' <<<"$job")
  steps_failed=$(jq -c '[(.steps // [])[] | select(.conclusion == "failure")]' <<<"$job")
  if [[ $(jq -r '(.steps // []) | length' <<<"$job") == 0 ]]; then
    echo 'ran zero steps'
    return
  fi
  if [[ $(jq -r 'length' <<<"$steps_failed") == 0 ]]; then
    echo 'no step failed (the runner ended the job)'
    return
  fi
  local notes
  notes=$(gh api "/repos/$repo/check-runs/$id/annotations" --jq '.[].message' 2>/dev/null || true)
  if grep -Eiq "$RUNNER_ANNOTATIONS" <<<"$notes"; then
    echo "runner annotation: $(grep -Eio "$RUNNER_ANNOTATIONS" <<<"$notes" | head -n 1)"
    return
  fi
  local real
  real=$(jq -r --arg re "^($SETUP_STEPS)\$" '[.[] | select(.name | test($re) | not) | .name] | first // empty' <<<"$steps_failed")
  if [[ -n $real ]]; then
    echo "!step '$real' failed, not a setup step"
    return
  fi
  local log
  log=$(gh api "/repos/$repo/actions/jobs/$id/logs" 2>/dev/null | tail -n 200 || true)
  if grep -Eiq "$NETWORK_ERRORS" <<<"$log"; then
    echo "setup step failed with a network error: $(grep -Eio "$NETWORK_ERRORS" <<<"$log" | head -n 1)"
  else
    echo '!setup step failed without a network error in its log'
  fi
}

refused=0
infra=0
ci_ok_failed=0
lines=()
while IFS= read -r job; do
  jname=$(jq -r '.name' <<<"$job" | tr -d '\r\n')
  facts=$(job_facts "$job")
  if [[ $jname == ci-ok ]]; then
    ci_ok_failed=1
    ci_ok_job=$job
    ci_ok_facts=$facts
    continue
  fi
  reason=$(classify "$job")
  if [[ $reason == '!'* ]]; then
    refused=1
    lines+=("$tag | $jname | $facts | not infra: ${reason#!}")
  else
    infra=$((infra + 1))
    lines+=("$tag | $jname | $facts | infra: $reason")
  fi
done <<<"$failed"

if ((ci_ok_failed)); then
  if ((infra > 0)) && ((refused == 0)); then
    lines+=("$tag | ci-ok | $ci_ok_facts | infra: every job it needs that failed was the runner's")
  elif ((infra == 0)) && ((refused == 0)); then
    reason=$(classify "$ci_ok_job")
    if [[ $reason == '!'* ]]; then
      refused=1
      lines+=("$tag | ci-ok | $ci_ok_facts | not infra: ${reason#!}")
    else
      infra=$((infra + 1))
      lines+=("$tag | ci-ok | $ci_ok_facts | infra: $reason")
    fi
  else
    lines+=("$tag | ci-ok | $ci_ok_facts | not infra: a job it needs failed for real")
  fi
fi

if ((refused)); then verdict='real failure, not rerun'; else verdict='runner failure'; fi
for line in "${lines[@]}"; do say "$line | $verdict"; done
((refused == 0 && ${#lines[@]} > 0)) || exit 0

if [[ -n ${RERUN_DRY_RUN:-} ]]; then
  say "$tag: dry run, would rerun the failed jobs."
  exit 0
fi
gh api -X POST "/repos/$repo/actions/runs/$RERUN_RUN_ID/rerun-failed-jobs" >/dev/null
say "$tag: reran the failed jobs (attempt 2)."
