#!/usr/bin/env bash
# Picks a runner for each of CI's two macOS jobs, `lint-test` and `emu-desktop`: the owner's Mac
# (runners labelled `simee-mac`) or a GitHub-hosted `macos-26`. docs/development.md "Self-hosted
# macOS runners".
#
# CI's `mac-route` job runs the base branch's copy of this script (checked out alone, from the
# base commit), in a job that runs none of the pull request's code, and only when the workflow's
# own expression says the run may use the Mac (SIMEE_MAC_POOL_ENABLED is `true`, a pull request
# from a branch of this repository, opened, pushed and started by the owner); that job's `mac_*`
# outputs, which the jobs' `runs-on` read, apply that expression again. So a pull request can't
# route itself to the Mac, and this script can only narrow the route: anything but `self-hosted`
# (an empty output included) means hosted. A change to this script takes effect once it is on
# main.
#
# A runner is free when, with SIMEE_MAC_RUNNER_READ_TOKEN (fine-grained, Administration: read),
# a `simee-mac` runner is online and idle; they are handed out in job order (lint-test first).
# Without the token every job is hosted, as is a token whose API call fails or an unreadable
# answer: hosted never queues, so a sleeping Mac never holds a run. The script doesn't read the
# pull request's scope (its job's outputs apply it), so it answers for both cases:
#   lint_test            lint-test's route;
#   emu_desktop          emu-desktop's route when lint-test runs too;
#   emu_desktop_alone    emu-desktop's route when lint-test doesn't run.
#
# Usage: bash scripts/ci/mac-pool-routing.sh
# Env:   SIMEE_MAC_POOL_ENABLED and ELIGIBLE (both `true`, or every job is hosted: a second check
#        of the workflow's expression), SIMEE_MAC_RUNNER_READ_TOKEN; GITHUB_REPOSITORY,
#        GITHUB_OUTPUT, GITHUB_STEP_SUMMARY (Actions); MAC_POOL_LABEL (default simee-mac);
#        MAC_POOL_ROUTING_TIMEOUT_SECONDS (default 30).
# Outputs (stdout and GITHUB_OUTPUT): lint_test=, emu_desktop=, emu_desktop_alone=
#        <self-hosted|hosted>, written together at the end.
set -euo pipefail

label="${MAC_POOL_LABEL:-simee-mac}"
timeout_seconds="${MAC_POOL_ROUTING_TIMEOUT_SECONDS:-30}"
jobs=(lint_test emu_desktop emu_desktop_alone)

summary() {
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n' "$@" >>"$GITHUB_STEP_SUMMARY"
  fi
}

# All outputs at once, so a step that fails midway leaves none (hosted) rather than some.
emit() { # key=value...
  printf '%s\n' "$@"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    printf '%s\n' "$@" >>"$GITHUB_OUTPUT"
  fi
}

# Every job hosted, for one reason.
all_hosted() {
  echo "mac pool: every macOS job hosted: $1"
  summary '## Mac pool routing' '' "Every macOS job runs on hosted \`macos-26\`: $1"
  local out=() job
  for job in "${jobs[@]}"; do
    out+=("$job=hosted")
  done
  emit "${out[@]}"
  exit 0
}

[[ ${SIMEE_MAC_POOL_ENABLED:-} == true ]] || all_hosted 'the SIMEE_MAC_POOL_ENABLED variable is not "true".'
[[ ${ELIGIBLE:-} == true ]] || all_hosted 'only the owner'\''s same-repository pull requests use the self-hosted runners (pushes to main, forks and other authors run hosted).'

# No token, no route: without seeing the runners a job could wait on a Mac that is asleep or off.
[[ -n ${SIMEE_MAC_RUNNER_READ_TOKEN:-} ]] || all_hosted 'there is no SIMEE_MAC_RUNNER_READ_TOKEN secret, so the runners could not be listed.'

[[ -n ${GITHUB_REPOSITORY:-} ]] || all_hosted 'GITHUB_REPOSITORY is not set, so the runners could not be listed.'
[[ $timeout_seconds =~ ^[1-9][0-9]*$ ]] || all_hosted 'MAC_POOL_ROUTING_TIMEOUT_SECONDS is not a positive integer.'
for command in gh jq timeout; do
  command -v "$command" >/dev/null 2>&1 || all_hosted "$command is not installed, so the runners could not be listed."
done
# timeout owns only this gh child.
if ! response="$(GH_TOKEN="$SIMEE_MAC_RUNNER_READ_TOKEN" timeout --foreground --signal=KILL \
  "${timeout_seconds}s" gh api --paginate "/repos/$GITHUB_REPOSITORY/actions/runners?per_page=100" 2>/dev/null)"; then
  printf '::warning title=Mac pool routing::%s\n' 'Listing the runners failed or timed out (can SIMEE_MAC_RUNNER_READ_TOKEN read repository runners?); every macOS job runs hosted.'
  all_hosted 'listing the runners failed or timed out.'
fi
# --paginate prints one object per page: check every page and runner.
if ! free="$(jq -e -s --arg label "$label" '
  if length > 0 and all(.[]; type == "object" and (.runners | type == "array")) then
    [.[].runners[] | if type == "object" and (.status | type == "string") and
      (.busy | type == "boolean") and (.labels | type == "array") and
      all(.labels[]; (.name | type == "string"))
      then select(([.labels[].name] | index($label)) != null and .status == "online" and (.busy | not))
      else error("invalid runner") end] | length
  else error("invalid runners response") end' <<<"$response" 2>/dev/null)"; then
  printf '::warning title=Mac pool routing::%s\n' 'The runners API answered something unreadable; every macOS job runs hosted.'
  all_hosted 'the runners API answered something unreadable.'
fi
source="$free idle \`$label\` runner(s) online"

echo "mac pool: $source"
route() { # runners the job needs free: 1 for the first job, 2 for the second
  if ((free >= $1)); then echo self-hosted; else echo hosted; fi
}
lint_test=$(route 1)
emu_desktop=$(route 2)
emu_desktop_alone=$(route 1)
summary '## Mac pool routing' '' "$source." '' '| Job | Route |' '| --- | ----- |' \
  "| \`lint-test\` | $lint_test |" \
  "| \`emu-desktop\` beside lint-test | $emu_desktop |" \
  "| \`emu-desktop\` alone | $emu_desktop_alone |"
emit "lint_test=$lint_test" "emu_desktop=$emu_desktop" "emu_desktop_alone=$emu_desktop_alone"
