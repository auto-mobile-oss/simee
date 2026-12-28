#!/usr/bin/env bash
# needs: jq, gh
# A ci.yml job that mek (tinkworks/mek) owns: `ci-ok` takes mek's check for it instead of running it
# (tinkworks/mek#161, one job at a time). Reads the check runs that mek's App, and only it, posted on the
# pull request's head and finds the one for FUNCTION (`mek / FUNCTION`, with or without its arguments).
#
#   scripts/ci/mek-check.sh FUNCTION [CHECK_RUNS_JSON]
#
# FUNCTION `mek` is mek's verdict (the check named `mek`: every job of the pipeline is done), which ci-ok takes
# for the jobs of MEK_JOBS that have no check of their own.
#
# A job's `report: "<name>"` in mek/pull-request.js (tinkworks/mek#455) makes mek post `mek / <name>` the moment that
# job ends: success, failure, or neutral when its `when` skipped it; in_progress while a newer run of the commit is going.
# scripts/ci/job-scope.sh maps a ci.yml job to that name and reads the check for it.
#
# Exit 0: mek's check passed (success, neutral or skipped). 1: it failed, or ended any other way.
# 3: mek posted no finished check within MEK_WAIT seconds (or its verdict finished without one): the caller runs the
# job itself, so a mek that is down or over its limit costs time, never a red `ci-ok`. A job without a `report:` gets
# no `mek / <function>` (since tinkworks/mek#349 only the verdict): lockRules reads once (MEK_WAIT=0) rather than wait.
#
# Env: GH_TOKEN, GITHUB_REPOSITORY, HEAD_SHA (the pull request's head), MEK_APP_ID (mek-tinkworks),
#      MEK_WAIT (seconds, default 60, 0 for one read; the verdict's caller sets 3300, a reported job's 900).
# With CHECK_RUNS_JSON (a saved `check-runs` answer) it reads that once and never calls GitHub: the tests.
set -uo pipefail
fn=${1:?usage: mek-check.sh FUNCTION [CHECK_RUNS_JSON]}
file=${2:-}
app=${MEK_APP_ID:-6201009}
wait=${MEK_WAIT:-60}
repo=${GITHUB_REPOSITORY:-}
head=${HEAD_SHA:-}

# FUNCTION `mek` is mek's verdict, the check named `mek`: every job of mek/pull-request.js passed. ci-ok takes it
# for the jobs the repository variable MEK_JOBS hands to mek.
if [[ $fn == mek ]]; then name=mek; else name="mek / $fn"; fi

# The newest check of mek's App for FUNCTION, as `status conclusion url`; nothing when there is none.
pick() {
  jq -r --arg fn "$name" --arg exact "$([[ $fn == mek ]] && echo true)" --argjson app "$app" '
    [.check_runs[]? | select(.app.id == $app and (.name == $fn or ($exact != "true" and (.name | startswith($fn + " ")))))]
    | sort_by(.started_at // "") | last // empty
    | "\(.status) \(.conclusion // "none") \(.html_url // "")"' "$1"
}

answer() {
  local status conclusion url
  read -r status conclusion url <<<"$1"
  [[ $status == completed ]] || return 3
  case $conclusion in
    success | neutral | skipped)
      echo "$name: $conclusion ($url)"
      return 0
      ;;
    *)
      echo "::error::$name: $conclusion. mek owns this job (tinkworks/mek#161): its check says why, $url"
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
    elif [[ $fn != mek ]] && jq -e --argjson app "$app" 'any(.check_runs[]?; .app.id == $app and .name == "mek" and .status == "completed")' "$tmp" >/dev/null; then
      # mek posts a job's check the moment the job ends, before its verdict: a finished verdict with no check of
      # this name means mek never made the call, and waiting longer would only cost time.
      echo "::warning::mek posted no finished check $name on $head: its verdict is in and has none"
      exit 3
    fi
  fi
  if ((SECONDS >= deadline)); then
    echo "::warning::mek posted no finished check $name on $head within ${wait}s"
    exit 3
  fi
  sleep 5
done
