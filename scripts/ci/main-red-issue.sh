#!/usr/bin/env bash
# Opens one `main-red` issue per workflow when a post-merge run on main failed, or comments on the
# open one when the first failing test differs from the last one recorded there. Never closes an
# issue (the owner does). The `workflow_run` workflow runs it on ubuntu-latest for each completed
# run (docs/development.md "What runs after a merge").
#
# The run is skipped, with a line saying why, unless it failed (not `cancelled`: a newer push
# cancels most runs on main), ran for a `push` or `schedule` on main and belongs to this
# repository (a fork's `main` also matches `branches: [main]`).
#
# The first failing test is the first libtest `test NAME ... FAILED` or nextest `FAIL [ ... ] NAME`
# line of the first failed job's log; with neither, the first failing step. A new issue also lists
# the commits since the last green run of the workflow, with their pull requests: a coalesced run
# covers several merges.
#
# A run that fails with a signal (SIGSEGV, SIGABRT) or a TIMEOUT line has no test-name line the
# script reads, so it falls back to the step name. The workflow that calls this needs a
# per-workflow concurrency group: the issue search index lags, so two runs of one workflow at once
# could open two issues.
#
# Usage: bash scripts/ci/main-red-issue.sh
# Env:   GH_TOKEN (issues: write, actions: read), GITHUB_REPOSITORY, MAIN_RED_RUN_ID (the failed
#        run), GITHUB_SERVER_URL (default https://github.com), MAIN_RED_DRY_RUN (set: print the
#        title and body, call no issue endpoint).
set -euo pipefail
# shellcheck source=scripts/ci/first-failing-step.sh
source "$(dirname "${BASH_SOURCE[0]}")/first-failing-step.sh"

: "${GH_TOKEN:?GH_TOKEN is not set}" "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}"
: "${MAIN_RED_RUN_ID:?MAIN_RED_RUN_ID is not set}"
server="${GITHUB_SERVER_URL:-https://github.com}"
label='main-red'
repo="$GITHUB_REPOSITORY"

run_json="$(gh api "/repos/$repo/actions/runs/$MAIN_RED_RUN_ID")"
field() { jq -r --arg k "$1" '.[$k] // empty' <<<"$run_json"; }
workflow="$(field name)"
sha="$(field head_sha)"
run_url="$(field html_url)"
[[ -n $run_url ]] || run_url="$server/$repo/actions/runs/$MAIN_RED_RUN_ID"
head_repo="$(jq -r '.head_repository.full_name // empty' <<<"$run_json")"

skip() {
  echo "skipped: $1"
  exit 0
}
[[ $(field conclusion) == failure ]] || skip "run $MAIN_RED_RUN_ID concluded '$(field conclusion)', not 'failure'"
case "$(field event)" in push | schedule) ;; *) skip "event '$(field event)' is not push or schedule" ;; esac
[[ $(field head_branch) == main ]] || skip "run is on '$(field head_branch)', not main"
[[ -z $head_repo || $head_repo == "$repo" ]] || skip "run is from the fork $head_repo"
[[ -n $workflow ]] || skip "run $MAIN_RED_RUN_ID has no workflow name"
# CI's nightly run has its own issue (nightly-red-issue.sh).
[[ $workflow == CI && $(field event) == schedule ]] && skip "the nightly CI run has nightly-red"

title="Main is red: $workflow"

# The first failing step and, from the failed job's log, the first failing test.
jobs_json="$(gh api --paginate "/repos/$repo/actions/runs/$MAIN_RED_RUN_ID/jobs?per_page=100" | jq -s '[.[].jobs[]]')"
failing="$(first_failing_step "$jobs_json")"
[[ -n $failing ]] || failing='unknown (no failed job in the jobs API answer)'
job_id="$(first_failing_job_id "$jobs_json")"

# gh 2.107.0 refuses a log with terminal escapes unless told otherwise; an older gh doesn't know
# the flag. Try with it, then without.
job_log() {
  gh api --allow-escape-sequences "/repos/$repo/actions/jobs/$1/logs" 2>/dev/null ||
    gh api "/repos/$repo/actions/jobs/$1/logs" 2>/dev/null || true
}
test_name=
if [[ -n $job_id ]]; then
  test_name="$(job_log "$job_id" | sed -E $'s/\x1b\\[[0-9;?]*[A-Za-z]//g' |
    grep -v -E 'TRY +[0-9]+ +(FAIL|TRY)' | grep -E 'test [^ ]+ \.\.\. FAILED|FAIL \[ *[0-9.]+s\]' | head -n 1 |
    sed -E -e 's/.*test ([^ ]+) \.\.\. FAILED.*/\1/' -e 's/.*FAIL \[ *[0-9.]+s\] +//' -e 's/[[:space:]]+$//' || true)"
fi
if [[ -n $test_name ]]; then
  key="test $test_name"
  first="test \`$test_name\` (of $failing)"
else
  key="$failing"
  first="$failing (no failed test line in the job's log)"
fi

# The commits since the last green run of this workflow on main, skipping cancelled runs, and green
# runs of a commit that also has a failed one (post-merge-mac.yml doesn't test a red commit twice).
workflow_id="$(field workflow_id)"
base_json="$(gh api "/repos/$repo/actions/workflows/$workflow_id/runs?branch=main&status=completed&per_page=100" 2>/dev/null |
  jq -c --argjson id "$MAIN_RED_RUN_ID" --arg ev "$(field event)" '[.workflow_runs[] | select(.id < $id and .event == $ev and (.conclusion == "success" or .conclusion == "failure"))]
    | ([.[] | select(.conclusion == "failure") | .head_sha]) as $red
    | [.[] | select(.conclusion == "failure" or (.head_sha as $s | $red | index($s) | not))]' || true)"
last_green="$(jq -r '[.[] | select(.conclusion == "success")] | first | select(. != null) | "\(.head_sha) \(.html_url)"' <<<"${base_json:-[]}" || true)"
previous="$(jq -r 'first | .conclusion // empty' <<<"${base_json:-[]}" || true)"
range="No earlier green run of this workflow on main was found, so the range is unknown."
if [[ -n $last_green ]]; then
  read -r base base_url <<<"$last_green"
  if [[ $base == "$sha" ]]; then
    range="The last green run ($base_url) ran this same commit: the failure is not from a change."
  else
    commits="$(gh api "/repos/$repo/compare/$base...$sha" 2>/dev/null |
      jq -r '"\(.total_commits) commit(s)\n" + ([.commits[-30:][] | "- \(.sha[0:8]) \(.commit.message | split("\n")[0])"] | join("\n"))' || true)"
    already=
    [[ $previous == failure ]] && already="Main was already red: the run before this one failed too, so the range starts at the last green run. "
    range="${already}Since the last green run ($base_url), $base...$sha ($server/$repo/compare/$base...$sha):"$'\n\n'"${commits:-the commit list could not be read}"
  fi
fi

body="A post-merge run of \`$workflow\` failed on main.

- First failing: $first
- Run: $run_url
- Commit: $sha

$range

Nothing closes this issue when main turns green: close it once main is fixed.

<!-- main-red-first-failing: $key -->"

if [[ -n ${MAIN_RED_DRY_RUN:-} ]]; then
  printf '%s\n\n%s\n' "$title" "$body"
  exit 0
fi

existing="$(gh issue list --repo "$repo" --state open --search "\"$title\" in:title" --json number,title --limit 20 |
  jq -r --arg t "$title" '[.[] | select(.title == $t)] | sort_by(.number) | first | .number // empty')"
if [[ -n $existing ]]; then
  recorded="$(gh issue view "$existing" --repo "$repo" --json body,comments |
    jq -r '[.body, (.comments[].body)] | map(capture("<!-- main-red-first-failing: (?<k>.*) -->")? | .k) | last // empty')"
  if [[ $recorded == "$key" ]]; then
    echo "#$existing already records the first failing test: no comment"
    exit 0
  fi
  gh issue comment "$existing" --repo "$repo" --body "Failed again, with a different first failure.

$body"
  echo "commented on #$existing"
else
  gh label create "$label" --repo "$repo" --color B60205 --description 'A post-merge run on main failed' >/dev/null 2>&1 || true
  gh issue create --repo "$repo" --title "$title" --label "$label" --body "$body" ||
    gh issue create --repo "$repo" --title "$title" --body "$body"
fi
