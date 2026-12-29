#!/usr/bin/env bash
# needs: jq
# What `ci-ok` expects of every job it needs, as one line of JSON for `ci-verdict result --plan` (#4116):
# {"checks":{"linux":{"run":true,"why":"..."},"lint-test":{"run":false,"why":"..."}}}.
# A job planned to run but skipped, or missing, is red; a job left out of the plan may be skipped.
# lock-rules is mek's (tinkworks/mek#161): `ci-ok` reads mek's check for it, so it is no job here. `runner-scope` runs this after its scope steps and writes `plan=` to its
# outputs. scripts/ci-scope.py stays the one thing that knows crates and `cfg`s: the scopes come in as
# `runner-scope`'s step outputs, and this only restates each job's own `if:` in ci.yml, so a typo in
# one of them reads as red. scripts/ci/test-ci-plan.sh checks the two against each other.
#
# Env: EVENT (github.event_name), DISPATCH_JOBS (inputs.jobs or the payload's, empty for all), MEK_JOBS (the jobs
#      mek owns on a pull request, or `all`),
#      STEP_OUTPUTS (JSON objects, one or more: the `scope` and `windows` steps' outputs),
#      GITHUB_OUTPUT (default: stdout only).
set -uo pipefail
event=${EVENT:-}
dispatch=${DISPATCH_JOBS:-all}
[[ -n $dispatch ]] || dispatch=all
dispatch=${dispatch// /}
outs=$(jq -cs 'map(select(type == "object")) | add // {}' <<<"${STEP_OUTPUTS:-}" 2>/dev/null) || outs='{}'

# Jobs with the `inputs.jobs` filter in their `if:`: every job but runner-scope and mac-route.
asked() { # JOB: a dispatch names it, or this is not a dispatch asking for a subset
  [[ $event != workflow_dispatch && $event != repository_dispatch ]] && return 0
  [[ $dispatch == all || ",$dispatch," == *",$1,"* ]] && return 0
  # `script-tests` was a step of `checks` (#3309): a dispatch that names `checks` names it too.
  [[ $1 == script-tests && ",$dispatch," == *",checks,"* ]]
}
out() { jq -r --arg k "$1" '.[$k] // "" | tostring' <<<"$outs"; }
is() { [[ $(out "$1") == true ]]; }
dispatched() { [[ $event == workflow_dispatch || $event == repository_dispatch ]]; }

# The jobs that don't start on a pull request when mek owns them (MEK_JOBS, a name or `all`; their own `if:`).
# The scoped jobs mek owns still start and skip their steps (scripts/ci/job-scope.sh), so they stay planned.
mek_jobs=",${MEK_JOBS:-},"
unscoped=" lint-test windows windows-openh264 "
rows=()
add() {
  local r=$2 w=$3
  if [[ $event == pull_request && $unscoped == *" $1 "* && ($mek_jobs == *",$1,"* || $mek_jobs == *",all,"*) ]]; then
    r=false w="mek owns it on pull requests (MEK_JOBS)"
  fi
  rows+=("$(jq -cn --arg j "$1" --argjson r "$r" --arg w "$w" '{($j): {run: $r, why: $w}}')")
}
# run JOB WHY-WHEN-RUNNING [WHY-WHEN-NOT]: a job whose `if:` is only the dispatch filter.
filtered() {
  if asked "$1"; then add "$1" true "$2"; else add "$1" false "a dispatch that names other jobs"; fi
}

add runner-scope true "no if: it always runs"
# The jobs mek can answer through `mek-route` (scripts/ci/mek-route.sh): on a pull request each is skipped when mek did,
# so a skip is right or wrong by what mek-route said, which this can't know yet. `mek-route.sh --verify` in ci-ok
# judges them all, whatever MEK_JOBS says now: the variable can change while a run waits for runners, so this job, mek-route
# and ci-ok may each have read another value.
route_script="$(dirname "${BASH_SOURCE[0]}")/mek-route.sh"
add mek-route false "skipped with MEK_JOBS empty; ci-ok's mek-route.sh --verify judges it"
routed() { [[ $event == pull_request && -n $(bash "$route_script" --checks "$1") ]]; }
add linux-host false "only when MEK_JOBS names linux; ci-ok's mek-route.sh --verify judges it"
add checks-host false "only when MEK_JOBS names checks or script-tests; ci-ok's mek-route.sh --verify judges it"
add mac-route true "no if: it always runs"
for j in checks script-tests linux-lint linux linux-tls-off linux-coverage ondevice-android host-app kvm-arm64-smoke mac-cross-lint windows-cross-lint wasm; do
  # Their scope is decided inside the job (scripts/ci/job-scope.sh), so a scoped-out one still succeeds.
  if routed "$j"; then
    add "$j" false "skipped when mek answered it; ci-ok's mek-route.sh --verify judges it"
  else filtered "$j" "the job runs; its steps read job-scope.sh"; fi
done
for j in windows windows-openh264; do
  if asked "$j" && is windows; then
    add "$j" true "windows scope"
  elif ! asked "$j"; then
    add "$j" false "a dispatch that names other jobs"
  else add "$j" false "windows scope is off: nothing it reads changed"; fi
done

# A push to main never runs it here: post-merge-mac.yml does (#4289).
mac=false
if [[ $event == push ]]; then
  :
elif is mac || is desktop_mac || is streaming_mac || is ondevice; then
  mac=true
fi
if ! asked lint-test; then
  add lint-test false "a dispatch that names other jobs"
elif [[ $mac == true && $event == pull_request && $(out pr_mac) == false ]]; then
  # No `ci:mac` label and no macOS-only path (scripts/ci/mac-pr-scope.sh): post-merge-mac.yml runs it (#4220).
  add lint-test false "a pull request without the ci:mac label or a macOS-only path: post-merge-mac.yml runs the Mac job"
elif [[ $mac == true ]]; then
  add lint-test true "the change reaches the Mac"
elif [[ $event == push ]]; then
  add lint-test false "a push: post-merge-mac.yml runs the Mac job"
else add lint-test false "nothing it reads changed"; fi

for j in lint-intel emu-release; do
  if ! asked "$j"; then
    add "$j" false "a dispatch that names other jobs"
  elif [[ $event == schedule ]] || dispatched; then
    add "$j" true "a schedule or a dispatch"
  else add "$j" false "only on a schedule or a dispatch"; fi
done

plan=$(printf '%s\n' "${rows[@]}" | jq -cs '{checks: add}')
if [[ -n ${GITHUB_OUTPUT:-} ]]; then echo "plan=$plan" >>"$GITHUB_OUTPUT"; else echo "plan=$plan"; fi
