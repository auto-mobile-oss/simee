#!/usr/bin/env bash
# Advisory: says how long each job of this run that ran on a self-hosted runner waited for it
# (started_at - created_at; a job still queued, its wait so far), in the job summary, and warns for
# a wait of MAC_QUEUE_STUCK_SECONDS (default 900) or more. It reads the jobs once, so no runner is
# held while `lint-test` waits (the earlier `mac-runner-queue` job polled for up to 15 minutes on
# a Linux runner, #3952). It never cancels anything and always exits 0, so it can't block a
# merge. CI's `ci-ok` job runs it as a step on ubuntu-latest once `lint-test` is done (gh and jq).
# docs/development.md "Self-hosted macOS runners".
#
# Usage: bash scripts/ci/mac-queue-wait.sh
# Env:   GH_TOKEN (actions: read), GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT,
#        GITHUB_STEP_SUMMARY; MAC_QUEUE_STUCK_SECONDS; MAC_QUEUE_NOW_CMD (the clock, for the tests).
set -euo pipefail

threshold="${MAC_QUEUE_STUCK_SECONDS:-900}"
now_cmd="${MAC_QUEUE_NOW_CMD:-date}"

give_up() {
  echo "::warning title=Self-hosted Mac queue::$1; the waits were not checked."
  exit 0
}

[[ $threshold =~ ^[1-9][0-9]*$ ]] || give_up 'MAC_QUEUE_STUCK_SECONDS must be a positive integer'
[[ -n ${GITHUB_REPOSITORY:-} && -n ${GITHUB_RUN_ID:-} && -n ${GH_TOKEN:-} ]] || give_up 'GITHUB_REPOSITORY, GITHUB_RUN_ID or GH_TOKEN is not set'
for command in gh jq; do
  command -v "$command" >/dev/null 2>&1 || give_up "$command is not installed"
done

endpoint="/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/attempts/${GITHUB_RUN_ATTEMPT:-1}/jobs?per_page=100"
remedy='Is a simee-mac runner online (gh api repos/auto-mobile-oss/simee/actions/runners)? Both may be busy with other runs. To send every macOS job to hosted runners, set the SIMEE_MAC_POOL_ENABLED variable to false and use "Re-run all jobs" (re-running only failed jobs keeps the old route; docs/development.md "Self-hosted macOS runners").'

response="$(gh api --paginate "$endpoint" 2>/dev/null)" || give_up 'the jobs API did not answer'
now="$("$now_cmd" +%s)"
# One line per self-hosted job: <wait seconds> <name> (<labels>). A job that never started
# (skipped, canceled in the queue) has no wait to report.
waits="$(jq -r -s --argjson now "$now" '
  if length > 0 and all(.[]; (.jobs | type == "array")) then
    .[].jobs[] | if (.name | type == "string") and (.labels | type == "array") and
      (.status | type == "string") and (.created_at | type == "string")
      then select((.labels | index("self-hosted")) != null) |
        (.created_at | fromdateiso8601) as $created |
        (if .status == "queued" then $now
         elif (.started_at | type) == "string" then (.started_at | fromdateiso8601)
         else empty end) as $until |
        "\(($until - $created) | if . < 0 then 0 else . end) \(.name | gsub("[\r\n]"; " ")) (\(.labels | map(gsub("[\r\n]"; " ")) | join(", ")))"
      else error("invalid job") end
  else error("invalid jobs response") end' <<<"$response" 2>/dev/null)" || give_up 'the jobs API answered something unreadable'

while IFS=' ' read -r seconds job; do
  [[ -n ${seconds:-} ]] || continue
  line="$job waited $((seconds / 60)) min $((seconds % 60)) s for a runner."
  echo "$line"
  if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then
    printf '%s\n' "$line" >>"$GITHUB_STEP_SUMMARY"
  fi
  if ((seconds >= threshold)); then
    message="$line $remedy"
    # Escape workflow-command data so a job name can't inject an annotation.
    printf '::warning title=Self-hosted Mac queue::%s\n' "${message//%/%25}"
  fi
done <<<"$waits"
exit 0
