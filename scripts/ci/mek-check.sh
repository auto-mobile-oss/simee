#!/usr/bin/env bash
# needs: jq, gh
# A ci.yml job that mek (tinkworks/mek) owns: `ci-ok` takes mek's check for it instead of running it
# (tinkworks/mek#161, one job at a time). Reads the check runs that mek's App, and only it, posted on the
# pull request's head and finds the one for FUNCTION (`mek / FUNCTION`, with or without its arguments).
#
#   scripts/ci/mek-check.sh FUNCTION [CHECK_RUNS_JSON]
#
# Exit 0: mek's check passed (success, neutral or skipped). 1: it failed, or ended any other way.
# 3: mek posted no finished check within MEK_WAIT seconds: the caller runs the job itself, so a mek
# that is down or over its limit costs time, never a red `ci-ok`.
#
# Env: GH_TOKEN, GITHUB_REPOSITORY, HEAD_SHA (the pull request's head), MEK_APP_ID (mek-tinkworks),
#      MEK_WAIT (seconds, default 60; mek answers in about 10 after a push, and ci-ok starts minutes later), GITHUB_STEP_SUMMARY.
# With CHECK_RUNS_JSON (a saved `check-runs` answer) it reads that once and never calls GitHub: the tests.
set -uo pipefail
fn=${1:?usage: mek-check.sh FUNCTION [CHECK_RUNS_JSON]}
file=${2:-}
app=${MEK_APP_ID:-6201009}
wait=${MEK_WAIT:-60}
repo=${GITHUB_REPOSITORY:-}
head=${HEAD_SHA:-}

# The newest check of mek's App for FUNCTION, as `status conclusion url`; nothing when there is none.
pick() {
  jq -r --arg fn "mek / $fn" --argjson app "$app" '
    [.check_runs[]? | select(.app.id == $app and (.name == $fn or (.name | startswith($fn + " "))))]
    | sort_by(.started_at // "") | last // empty
    | "\(.status) \(.conclusion // "none") \(.html_url // "")"' "$1"
}

answer() {
  local status conclusion url
  read -r status conclusion url <<<"$1"
  [[ $status == completed ]] || return 3
  case $conclusion in
    success | neutral | skipped)
      echo "mek / $fn: $conclusion ($url)"
      return 0
      ;;
    *)
      echo "::error::mek / $fn: $conclusion. mek owns this job (tinkworks/mek#161): its check says why, $url"
      return 1
      ;;
  esac
}

if [[ -n $file ]]; then
  found=$(pick "$file") || exit 1
  [[ -n $found ]] || exit 3
  answer "$found"
  exit
fi

[[ -n $repo && -n $head ]] || {
  echo "::error::mek-check.sh: GITHUB_REPOSITORY and HEAD_SHA are needed"
  exit 1
}
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
deadline=$((SECONDS + wait))
while :; do
  if gh api "repos/$repo/commits/$head/check-runs?app_id=$app&per_page=100" >"$tmp" 2>/dev/null; then
    found=$(pick "$tmp")
    if [[ -n $found ]]; then
      answer "$found"
      rc=$?
      [[ $rc == 3 ]] || exit "$rc"
    fi
  fi
  if ((SECONDS >= deadline)); then
    echo "::warning::mek posted no finished check for $fn on $head within ${wait}s: ci-ok runs it itself"
    exit 3
  fi
  sleep 5
done
