#!/usr/bin/env bash
# needs: jq, gh, git, python3
# The ci.yml jobs mek (tinkworks/mek) answers on a pull request, with GitHub's runners as the fallback
# (tinkworks/mek#161). `mek-route` waits here for mek's checks, on one runner for all of these jobs; a job
# then starts on GitHub only when mek gave it no answer, so a mek that is down, slow, out of machines or at
# its monthly limit costs time and never a red `ci-ok`.
#
#   scripts/ci/mek-route.sh             wait, then write `done=,job,job,`: the jobs that needn't run here
#   scripts/ci/mek-route.sh --checks JOB    the mek checks that stand for JOB; nothing for a job not routed here
#   scripts/ci/mek-route.sh --verify    ci-ok, on every pull request: each routed job passed here or is in `done`
#                                       (NEEDS_JSON). It doesn't read MEK_JOBS, which may have changed since mek-route ran
#
# `checks` and `script-tests` have a route of their own, ci.yml's `checks-host` (MEK_ROUTE=checks): `mek-route` ends with mek's slowest
# test, and a job that needs it starts after that even when MEK_JOBS doesn't name the job. `checks-host` starts only when
# MEK_JOBS names one of the two, and runs what mek can't of them (checks.sh's `repo` and `dex` lanes, the links) before it waits.
#
# A job is done when the change doesn't reach it (scripts/ci/job-scope.sh, the same rule the job itself uses) or
# when every check that stands for it passed. mek decides on its own what a change reaches, so a check mek
# skipped (`neutral`) where job-scope.sh says the job has work counts as no answer. A check that failed because
# the command did ("Failed with exit code N") is red, with no second try here; any other failure (no machine,
# a machine that never reported, a timeout, the limit) is no answer.
#
# Env: MEK_ROUTE (`checks` for that route, else the Rust jobs'), MEK_JOBS, GITHUB_EVENT_NAME, GH_TOKEN, GITHUB_REPOSITORY, HEAD_SHA (the pull request's head), GITHUB_OUTPUT,
#      MEK_APP_ID, MEK_ROUTE_WAIT (seconds for all checks, default 600), MEK_ALIVE_WAIT (seconds for the first
#      check of any kind, default 150: `mek / repo-rules` needs no machine and comes at once),
#      MEK_ROUTE_POLL (seconds between reads, default 20: the token of a
#      repository's runs has 1,000 requests an hour for all of them), JOB_SCOPE (default scripts/ci/job-scope.sh).
set -uo pipefail

routed=(linux linux-lint linux-tls-off mac-cross-lint windows-cross-lint wasm ondevice-android)
routed_checks=(checks script-tests)

# The checks (`report:` names in mek/pull-request.js) that stand for JOB. `name` has to pass whenever the job has
# work; `name:scope` only when that scope of ci-scope.py is true; `name?` may be skipped by mek: it runs again,
# with other features, crates the job's other checks cover. `linux-tls-off` has no other check, and its tests read
# files that aren't Rust (docs/, ondevice/), which mek doesn't count for it, so a skip sends it to GitHub. So it is for `linux`,
# whose tests that mek's machines can't run are ci.yml's `linux-host`: --verify wants that job green when mek answered `linux`.
checks() {
  case $1 in
    linux) echo "linux-tests" ;;
    linux-lint) echo "linux-lint linux-doc linux-lint-codecs?" ;;
    linux-tls-off) echo "linux-tls-off" ;;
    mac-cross-lint) echo "mac-lint:lint mac-doc:lint mac-lint-desktop:desktop mac-lint-scene:desktop" ;;
    windows-cross-lint) echo "windows-cross-lint" ;;
    wasm) echo "wasm" ;;
    ondevice-android) echo "ondevice-android" ;;
    checks) echo "checks-text checks-shell checks-fmt checks-fmt-files checks-lock-desktop checks-lock-website checks-lock-player checks-lock-tear checks-python-tests checks-python-lint checks-go-fmt checks-go-test" ;;
    script-tests) echo "script-tests" ;;
    *) ;;
  esac
}

owned() { [[ ${GITHUB_EVENT_NAME:-} == pull_request && (",${MEK_JOBS:-}," == *",$1,"* || ",${MEK_JOBS:-}," == *",all,"*) ]]; }
group=("${routed[@]}")
[[ ${MEK_ROUTE:-} != checks ]] || group=("${routed_checks[@]}")
mine=()
for job in "${group[@]}"; do
  if owned "$job"; then mine+=("$job"); fi
done

case ${1:-} in
  --checks)
    checks "${2:?usage: mek-route.sh --checks JOB}"
    exit 0
    ;;
  --verify)
    needs=${NEEDS_JSON:?NEEDS_JSON is needed}
    rc=0
    for job in "${routed[@]}" "${routed_checks[@]}"; do
      router=mek-route
      [[ " ${routed_checks[*]} " != *" $job "* ]] || router=checks-host
      done_jobs=$(jq -r --arg r "$router" '.[$r].outputs.done // ""' <<<"$needs") || exit 1
      route=$(jq -r --arg r "$router" '.[$r].result // "missing"' <<<"$needs") || exit 1
      result=$(jq -r --arg j "$job" '.[$j].result // "missing"' <<<"$needs") || exit 1
      if [[ $result == success ]]; then
        echo "$job: ran on GitHub"
      elif [[ $result == skipped && $route == success && $done_jobs == *",$job,"* ]]; then
        echo "$job: mek answered it, or the change doesn't reach it"
      else
        echo "::error::$job is $result, and $router ($route) doesn't say that mek answered it"
        rc=1
      fi
    done
    host=$(jq -r '."linux-host".result // "missing"' <<<"$needs") || exit 1
    if [[ $(jq -r '.linux.result // "missing"' <<<"$needs") == skipped && $host != success ]]; then
      echo "::error::mek answered linux, and linux-host, which runs the tests mek can't, is $host"
      rc=1
    fi
    exit "$rc"
    ;;
  "") ;;
  *)
    echo "usage: mek-route.sh [--checks JOB | --verify]" >&2
    exit 2
    ;;
esac

app=${MEK_APP_ID:-6201009}
poll=${MEK_ROUTE_POLL:-20}
done_list=,
red=0
finish() {
  echo "done=$done_list"
  if [[ -n ${GITHUB_OUTPUT:-} ]]; then echo "done=$done_list" >>"$GITHUB_OUTPUT"; fi
  exit "$red"
}
((${#mine[@]})) || finish

# What the change reaches. A scope that can't be read says every job has work.
scopes=$(GITHUB_OUTPUT='' bash "${JOB_SCOPE:-scripts/ci/job-scope.sh}") || scopes=
waiting=()
for job in "${mine[@]}"; do
  if [[ -n $scopes && $(bash "${JOB_SCOPE:-scripts/ci/job-scope.sh}" --decide "$job" <<<"$scopes") == run=false ]]; then
    echo "$job: the change doesn't reach it"
    done_list+="$job,"
  else
    waiting+=("$job")
  fi
done
((${#waiting[@]})) || finish

tmp=$(mktemp)
trap 'rm -f "$tmp" "$tmp.err"' EXIT

# state NAME: the newest check `mek / NAME` of mek's App: pass, skip, red, none (no answer will come) or pending.
state() {
  jq -r --arg name "mek / $1" --argjson app "$app" '
    [.check_runs[]? | select(.app.id == $app)] as $mek
    | any($mek[]; .name == "mek" and .status == "completed") as $over
    | [$mek[] | select(.name == $name)] | sort_by(.started_at // "") | last
    | if . == null or .status != "completed" then (if $over then "none" else "pending" end)
      elif .conclusion == "success" then "pass"
      elif .conclusion == "neutral" or .conclusion == "skipped" then "skip"
      elif (.output.title // "") | startswith("Failed with exit code") then "red"
      else "none" end' "$tmp"
}

# judge JOB: pass, red, none or pending, over all its checks.
judge() {
  local check name scope answer all=pass
  for check in $(checks "$1"); do
    name=${check%%[:?]*}
    answer=$(state "$name") || answer="pending"
    if [[ $answer == skip ]]; then
      scope=${check#*:}
      if [[ $check == *\? || ($check == *:* && $(sed -n "s/^$scope=//p" <<<"$scopes" | tail -n 1) == false) ]]; then
        answer=pass
      else
        answer=none
      fi
    fi
    case $answer in
      red)
        echo red
        return
        ;;
      none) all=none ;;
      pending | "") [[ $all == none ]] || all="pending" ;;
      *) ;;
    esac
  done
  echo "$all"
}

read_ok=0
unread=
start=$SECONDS
while :; do
  unread=
  if gh api "repos/${GITHUB_REPOSITORY:-}/commits/${HEAD_SHA:-}/check-runs?app_id=$app&per_page=100" >"$tmp" 2>"$tmp.err"; then read_ok=1; else unread="GitHub refused the last read of mek's checks ($(head -c 200 "$tmp.err" | tr '\n' ' ')). "; fi
  left=()
  if ((read_ok)); then
    for job in "${waiting[@]}"; do
      case $(judge "$job") in
        pass)
          echo "$job: mek passed it ($((SECONDS - start)) s)"
          done_list+="$job,"
          ;;
        red)
          echo "::error::$job: mek ran it and it failed. This commit's checks from mek say why (mek / $(checks "$job" | sed 's/[:?][a-z]*//g; s/ /, /g'))"
          done_list+="$job,"
          red=1
          ;;
        none) echo "::warning::$job: mek has no answer for it, so it runs here" ;;
        *) left+=("$job") ;;
      esac
    done
  else
    left=("${waiting[@]}")
  fi
  waiting=(${left[@]+"${left[@]}"})
  ((${#waiting[@]})) || finish
  alive=$(jq -r --argjson app "$app" 'any(.check_runs[]?; .app.id == $app)' "$tmp" 2>/dev/null)
  if [[ $alive != true ]] && ((SECONDS - start >= ${MEK_ALIVE_WAIT:-150})); then
    echo "::warning::${unread}No check from mek in ${MEK_ALIVE_WAIT:-150} s, so these run here: ${waiting[*]}"
    finish
  fi
  if ((SECONDS - start >= ${MEK_ROUTE_WAIT:-600})); then
    echo "::warning::${unread}mek didn't finish in ${MEK_ROUTE_WAIT:-600} s, so these run here: ${waiting[*]}"
    finish
  fi
  sleep "$poll"
done
