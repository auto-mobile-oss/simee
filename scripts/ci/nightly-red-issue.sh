#!/usr/bin/env bash
# Opens one issue when the nightly run's macOS `lint-test` failed, or comments on the open issue
# with the same title: the first failing step, the commits since the last green nightly run and
# the run's link. Never closes an issue (the owner does). CI's `nightly-red` job runs it on
# ubuntu-latest, only for a failed `schedule` run (docs/development.md "What a pull request
# runs").
#
# Usage: bash scripts/ci/nightly-red-issue.sh
# Env:   GH_TOKEN (issues: write, actions: read), GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_SHA,
#        GITHUB_SERVER_URL (default https://github.com), NIGHTLY_JOB (default lint-test),
#        NIGHTLY_ISSUE_DRY_RUN (set: print the title and body, call no issue endpoint).
set -euo pipefail

: "${GH_TOKEN:?GH_TOKEN is not set}" "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}"
: "${GITHUB_RUN_ID:?GITHUB_RUN_ID is not set}" "${GITHUB_SHA:?GITHUB_SHA is not set}"
server="${GITHUB_SERVER_URL:-https://github.com}"
job="${NIGHTLY_JOB:-lint-test}"
title='Nightly full macOS run failed on main'
label='nightly-macos-red'
run_url="$server/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"

# The first failing step: the lowest-numbered failed step of the job, else the first failed job.
jobs_json="$(gh api --paginate "/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/jobs?per_page=100" | jq -s '[.[].jobs[]]')"
failing="$(jq -r --arg job "$job" '
  def failed: .conclusion == "failure";
  ([.[] | select(.name == $job)] | first // empty) as $j
  | ( [($j.steps // [])[] | select(failed)] | sort_by(.number) | first | .name ) as $s
  | if $s != null then "step `\($s)` of job `\($j.name)`"
    elif $j != null then "job `\($j.name)` (no step failed: the runner may have been lost)"
    else ([.[] | select(failed)] | first | if . then "job `\(.name)`" else empty end) end
' <<<"$jobs_json")"
[[ -n $failing ]] || failing='unknown (no failed job in the jobs API answer)'

# The last green nightly run on main, and the commits since it.
last="$(gh api "/repos/$GITHUB_REPOSITORY/actions/workflows/ci.yml/runs?event=schedule&status=success&branch=main&per_page=1" 2>/dev/null |
  jq -r '.workflow_runs[0] | select(. != null) | "\(.head_sha) \(.html_url)"' || true)"
range="No earlier green nightly run was found, so the range is unknown."
if [[ -n $last ]]; then
  read -r base base_url <<<"$last"
  if [[ $base == "$GITHUB_SHA" ]]; then
    range="The last green nightly ($base_url) ran this same commit: the failure is not from a change."
  else
    commits="$(gh api "/repos/$GITHUB_REPOSITORY/compare/$base...$GITHUB_SHA" 2>/dev/null |
      jq -r '"\(.total_commits) commit(s)\n" + ([.commits[-30:][] | "- \(.sha[0:8]) \(.commit.message | split("\n")[0])"] | join("\n"))' || true)"
    range="Since the last green nightly ($base_url), $base...$GITHUB_SHA ($server/$GITHUB_REPOSITORY/compare/$base...$GITHUB_SHA):"$'\n\n'"${commits:-the commit list could not be read}"
  fi
fi

body="The nightly full macOS run failed.

- First failing: $failing
- Run: $run_url
- Commit: $GITHUB_SHA

$range

A green nightly closes nothing: close this issue once main is fixed."

if [[ -n ${NIGHTLY_ISSUE_DRY_RUN:-} ]]; then
  printf '%s\n\n%s\n' "$title" "$body"
  exit 0
fi

existing="$(gh issue list --repo "$GITHUB_REPOSITORY" --state open --search "\"$title\" in:title" --json number,title --limit 20 |
  jq -r --arg t "$title" '[.[] | select(.title == $t)] | sort_by(.number) | first | .number // empty')"
if [[ -n $existing ]]; then
  gh issue comment "$existing" --repo "$GITHUB_REPOSITORY" --body "Failed again.

$body"
  echo "commented on #$existing"
else
  gh label create "$label" --repo "$GITHUB_REPOSITORY" --color B60205 --description 'The nightly full macOS run failed' >/dev/null 2>&1 || true
  gh issue create --repo "$GITHUB_REPOSITORY" --title "$title" --label "$label" --body "$body" ||
    gh issue create --repo "$GITHUB_REPOSITORY" --title "$title" --body "$body"
fi
