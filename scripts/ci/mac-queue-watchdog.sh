#!/usr/bin/env bash
# Advisory: says when a job of this run has waited for a self-hosted runner longer than
# MAC_QUEUE_STUCK_SECONDS (default 900), as a warning and in the job summary. It never cancels
# anything and always exits 0, so it can't block a merge; it stops once no self-hosted job of the
# run is queued. CI's `mac-runner-queue` job runs it on ubuntu-latest (gh, jq and timeout).
# docs/development.md "Self-hosted macOS runners".
#
# Usage: bash scripts/ci/mac-queue-watchdog.sh
# Env:   GH_TOKEN (actions: read), GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_RUN_ATTEMPT,
#        GITHUB_STEP_SUMMARY; MAC_QUEUE_STUCK_SECONDS, MAC_QUEUE_POLL_SECONDS (default 30);
#        MAC_QUEUE_NOW_CMD and MAC_QUEUE_SLEEP_CMD (the clock and the wait, for the tests).
set -euo pipefail

threshold="${MAC_QUEUE_STUCK_SECONDS:-900}"
interval="${MAC_QUEUE_POLL_SECONDS:-30}"
now_cmd="${MAC_QUEUE_NOW_CMD:-date}"
sleep_cmd="${MAC_QUEUE_SLEEP_CMD:-sleep}"

give_up() {
  echo "::warning title=Self-hosted Mac queue::$1; the queue was not checked."
  exit 0
}

for value in "$threshold" "$interval"; do
  [[ $value =~ ^[1-9][0-9]*$ ]] || give_up 'MAC_QUEUE_STUCK_SECONDS and MAC_QUEUE_POLL_SECONDS must be positive integers'
done
[[ -n ${GITHUB_REPOSITORY:-} && -n ${GITHUB_RUN_ID:-} && -n ${GH_TOKEN:-} ]] || give_up 'GITHUB_REPOSITORY, GITHUB_RUN_ID or GH_TOKEN is not set'
for command in gh jq timeout; do
  command -v "$command" >/dev/null 2>&1 || give_up "$command is not installed"
done

endpoint="/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/attempts/${GITHUB_RUN_ATTEMPT:-1}/jobs?per_page=100"
remedy='Is a simee-mac runner online (gh api repos/auto-mobile-oss/simee/actions/runners)? Both may be busy with other runs. To send every macOS job to hosted runners, set the SIMEE_MAC_POOL_ENABLED variable to false and use "Re-run all jobs" (re-running only failed jobs keeps the old route; docs/development.md "Self-hosted macOS runners").'
start="$("$now_cmd" +%s)"
deadline=$((start + threshold + 2 * interval))
first=1

while :; do
  now="$("$now_cmd" +%s)"
  remaining=$((deadline - now))
  if ((remaining <= 0)); then
    echo 'Self-hosted queue watch reached its time bound.'
    exit 0
  fi
  # timeout owns only this gh child.
  if response="$(timeout --foreground --signal=KILL "${remaining}s" gh api --paginate "$endpoint" 2>/dev/null)" &&
    queued="$(jq -c -e -s '
      if length > 0 and all(.[]; (.jobs | type == "array")) then
        [.[].jobs[] | if (.name | type == "string") and (.labels | type == "array") and
          (.status | type == "string") and (.created_at | type == "string")
          then select((.labels | index("self-hosted")) != null and .status == "queued") |
            {name, labels, created: (.created_at | fromdateiso8601)}
          else error("invalid job") end]
      else error("invalid jobs response") end' <<<"$response" 2>/dev/null)"; then
    now="$("$now_cmd" +%s)"
    stuck="$(jq -r --argjson now "$now" --argjson threshold "$threshold" '
      .[] | ($now - .created) as $age | select($age >= $threshold) |
      "\(.name | gsub("[\r\n]"; " ")) (\(.labels | map(gsub("[\r\n]"; " ")) | join(", "))) has waited \(($age / 60) | floor) minutes"
      ' <<<"$queued")" || stuck=''
    if [[ -n $stuck ]]; then
      while IFS= read -r job; do
        message="$job. $remedy"
        # Escape workflow-command data so a job name can't inject an annotation.
        escaped="${message//%/%25}"
        printf '::warning title=Self-hosted Mac queue::%s\n' "$escaped"
        if [[ -n ${GITHUB_STEP_SUMMARY:-} ]]; then
          printf '%s\n' "$message" >>"$GITHUB_STEP_SUMMARY"
        fi
      done <<<"$stuck"
      exit 0
    fi
    if ((first == 0)) && [[ $(jq length <<<"$queued") == 0 ]]; then
      echo 'No self-hosted job of this run is queued.'
      exit 0
    fi
  else
    echo '::warning::The jobs API answered something unreadable; still watching.'
  fi
  first=0
  now="$("$now_cmd" +%s)"
  remaining=$((deadline - now))
  delay=$((interval < remaining ? interval : remaining))
  ((delay > 0)) || continue
  "$sleep_cmd" "$delay"
done
