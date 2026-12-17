#!/usr/bin/env bash
# needs: jq
# What `ci-ok` expects of every job it needs, as one line of JSON for `ci-verdict result --plan` (#4116):
# {"checks":{"linux":{"run":true,"why":"..."},"lint-test":{"run":false,"why":"..."}}}.
# A job planned to run but skipped, or missing, is red; a job left out of the plan (`lock-rules` off a
# pull request) may be skipped. `runner-scope` runs this after its scope steps and writes `plan=` to its
# outputs. scripts/ci-scope.py stays the one thing that knows crates and `cfg`s: the scopes come in as
# `runner-scope`'s step outputs, and this only restates each job's own `if:` in ci.yml, so a typo in
# one of them reads as red. scripts/ci/test-ci-plan.sh checks the two against each other.
#
# Env: EVENT (github.event_name), DISPATCH_JOBS (inputs.jobs or the payload's, empty for all),
#      STEP_OUTPUTS (JSON objects, one or more: the `scope` and `windows` steps' outputs),
#      GITHUB_OUTPUT (default: stdout only).
set -uo pipefail
event=${EVENT:-}
dispatch=${DISPATCH_JOBS:-all}
[[ -n $dispatch ]] || dispatch=all
dispatch=${dispatch// /}
outs=$(jq -cs 'map(select(type == "object")) | add // {}' <<<"${STEP_OUTPUTS:-}" 2>/dev/null) || outs='{}'

# Jobs with the `inputs.jobs` filter in their `if:`: every job but runner-scope, mac-route and lock-rules.
asked() { # JOB: a dispatch names it, or this is not a dispatch asking for a subset
  [[ $event != workflow_dispatch && $event != repository_dispatch ]] && return 0
  [[ $dispatch == all || ",$dispatch," == *",$1,"* ]]
}
out() { jq -r --arg k "$1" '.[$k] // "" | tostring' <<<"$outs"; }
is() { [[ $(out "$1") == true ]]; }
dispatched() { [[ $event == workflow_dispatch || $event == repository_dispatch ]]; }

rows=()
add() { rows+=("$(jq -cn --arg j "$1" --argjson r "$2" --arg w "$3" '{($j): {run: $r, why: $w}}')"); }
# run JOB WHY-WHEN-RUNNING [WHY-WHEN-NOT]: a job whose `if:` is only the dispatch filter.
filtered() {
  if asked "$1"; then add "$1" true "$2"; else add "$1" false "a dispatch that names other jobs"; fi
}

add runner-scope true "no if: it always runs"
add mac-route true "no if: it always runs"
for j in checks linux-lint linux linux-tls-off linux-coverage ondevice-android kvm-arm64-smoke mac-cross-lint windows-cross-lint wasm; do
  # Their scope is decided inside the job (scripts/ci/job-scope.sh), so a scoped-out one still succeeds.
  filtered "$j" "the job runs; its steps read job-scope.sh"
done
for j in windows windows-openh264; do
  if asked "$j" && is windows; then
    add "$j" true "windows scope"
  elif ! asked "$j"; then
    add "$j" false "a dispatch that names other jobs"
  else add "$j" false "windows scope is off: nothing it reads changed"; fi
done
if [[ $event == pull_request ]]; then add lock-rules true "a pull request"; else add lock-rules false "only on a pull request"; fi

# A push to main never runs it here: post-merge-mac.yml does (#4289).
mac=false
if [[ $event == push ]]; then
  :
elif is mac || is desktop_mac || is streaming_mac || is ondevice; then
  mac=true
fi
if ! asked lint-test; then
  add lint-test false "a dispatch that names other jobs"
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
