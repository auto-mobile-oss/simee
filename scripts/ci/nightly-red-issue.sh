#!/usr/bin/env bash
# Opens one issue when the nightly run's macOS `lint-test` failed, or comments on the open issue
# with the same title: the first failing step, the commits since the last green nightly run and
# the run's link. Another scheduled workflow names itself with NIGHTLY_WHAT and NIGHTLY_WORKFLOW
# (`x86-images.yml` does, #4108); its issue then lists every job that failed. Never closes an issue (the owner does). CI's `nightly-red` job runs it on
# ubuntu-latest, only for a failed `schedule` run (docs/development.md "What a pull request
# runs").
#
# Usage: bash scripts/ci/nightly-red-issue.sh
# Env:   GH_TOKEN (issues: write, actions: read), GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_SHA,
#        GITHUB_SERVER_URL (default https://github.com), NIGHTLY_JOB (default lint-test
#        in ci.yml, the first failed job in another workflow), NIGHTLY_WHAT (what failed, for the title and the text),
#        NIGHTLY_WORKFLOW (its file, default ci.yml), NIGHTLY_LABEL (default nightly-macos-red),
#        NIGHTLY_ISSUE_DRY_RUN (set: print the title and body, call no issue endpoint).
set -euo pipefail

: "${GH_TOKEN:?GH_TOKEN is not set}" "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}"
: "${GITHUB_RUN_ID:?GITHUB_RUN_ID is not set}" "${GITHUB_SHA:?GITHUB_SHA is not set}"
server="${GITHUB_SERVER_URL:-https://github.com}"
workflow="${NIGHTLY_WORKFLOW:-ci.yml}"
what="${NIGHTLY_WHAT:-Nightly full macOS run}"
label="${NIGHTLY_LABEL:-nightly-macos-red}"
job="${NIGHTLY_JOB:-}"
[[ -n $job || $workflow != ci.yml ]] || job=lint-test
title="$what failed on main"
run_url="$server/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"

# The first failing step: the lowest-numbered failed step of the job, else the first failed job.
# shellcheck source=scripts/ci/first-failing-step.sh
source "$(dirname "${BASH_SOURCE[0]}")/first-failing-step.sh"
jobs_json="$(gh api --paginate "/repos/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID/jobs?per_page=100" | jq -s '[.[].jobs[]]')"
failing="$(first_failing_step "$jobs_json" "$job")"
[[ -n $failing ]] || failing='unknown (no failed job in the jobs API answer)'
all=
[[ -n $job ]] || all=$'\n- Failed jobs: '"$(jq -r '[.[] | select(.conclusion == "failure") | "`\(.name)`"] | join(", ")' <<<"$jobs_json")"

# The last green scheduled run on main, and the commits since it.
last="$(gh api "/repos/$GITHUB_REPOSITORY/actions/workflows/$workflow/runs?event=schedule&status=success&branch=main&per_page=1" 2>/dev/null |
  jq -r '.workflow_runs[0] | select(. != null) | "\(.head_sha) \(.html_url)"' || true)"
range="No earlier green scheduled run was found, so the range is unknown."
if [[ -n $last ]]; then
  read -r base base_url <<<"$last"
  if [[ $base == "$GITHUB_SHA" ]]; then
    range="The last green one ($base_url) ran this same commit: the failure is not from a change."
  else
    commits="$(gh api "/repos/$GITHUB_REPOSITORY/compare/$base...$GITHUB_SHA" 2>/dev/null |
      jq -r '"\(.total_commits) commit(s)\n" + ([.commits[-30:][] | "- \(.sha[0:8]) \(.commit.message | split("\n")[0])"] | join("\n"))' || true)"
    range="Since the last green one ($base_url), $base...$GITHUB_SHA ($server/$GITHUB_REPOSITORY/compare/$base...$GITHUB_SHA):"$'\n\n'"${commits:-the commit list could not be read}"
  fi
fi

body="$what failed on main, on its schedule.

- First failing: $failing$all
- Run: $run_url
- Commit: $GITHUB_SHA

$range

A green run closes nothing: close this issue once main is fixed."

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
  gh label create "$label" --repo "$GITHUB_REPOSITORY" --color B60205 --description "$what failed" >/dev/null 2>&1 || true
  gh issue create --repo "$GITHUB_REPOSITORY" --title "$title" --label "$label" --body "$body" ||
    gh issue create --repo "$GITHUB_REPOSITORY" --title "$title" --body "$body"
fi
