#!/usr/bin/env bash
# Picks a runner for each of CI's two macOS jobs, `lint-test` and `emu-desktop`: the owner's Mac
# (runners labelled `simee-mac`) or a GitHub-hosted `macos-26`. Run by the `changes` job; the
# jobs' `runs-on` read its outputs, and anything but `self-hosted` (an empty output included)
# means hosted. docs/development.md "Self-hosted macOS runners".
#
# A job goes self-hosted only when all of these hold:
#   - SIMEE_MAC_POOL_ENABLED is `true` (the repository variable: the switch);
#   - ELIGIBLE is `true` (the workflow's rule: a push to main, or a same-repository pull request
#     by the owner; never a fork's);
#   - the job runs in this run (LINT_TEST_RUNS / EMU_DESKTOP_RUNS are `true`);
#   - a runner is free for it. With SIMEE_MAC_RUNNER_READ_TOKEN (fine-grained, Administration:
#     read), free means `simee-mac` runners that are online and idle, handed out in job order
#     (lint-test first). Without the token, one runner is assumed free: lint-test self-hosted,
#     emu-desktop hosted (or emu-desktop self-hosted when lint-test doesn't run). A token whose
#     API call fails, or an unreadable answer, sends both hosted: hosted never queues.
#
# Usage: bash scripts/ci/mac-pool-routing.sh
# Env:   the variables above; GITHUB_REPOSITORY, GITHUB_OUTPUT, GITHUB_STEP_SUMMARY (Actions);
#        MAC_POOL_LABEL (default simee-mac); MAC_POOL_ROUTING_TIMEOUT_SECONDS (default 30).
# Outputs (stdout and GITHUB_OUTPUT): lint_test=<self-hosted|hosted>, emu_desktop=<...>.
set -euo pipefail

label="${MAC_POOL_LABEL:-simee-mac}"
timeout_seconds="${MAC_POOL_ROUTING_TIMEOUT_SECONDS:-30}"
jobs=(lint_test emu_desktop)

summary() {
  if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
    printf '%s\n' "$@" >>"$GITHUB_STEP_SUMMARY"
  fi
}

emit() {
  printf '%s=%s\n' "$1" "$2"
  if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
    printf '%s=%s\n' "$1" "$2" >>"$GITHUB_OUTPUT"
  fi
}

# Every job hosted, for one reason.
all_hosted() {
  echo "mac pool: every macOS job hosted: $1"
  summary '## Mac pool routing' '' "Every macOS job runs on hosted \`macos-26\`: $1"
  for job in "${jobs[@]}"; do
    emit "$job" hosted
  done
  exit 0
}

runs() { # job key: does it run in this run?
  case $1 in
    lint_test) [[ ${LINT_TEST_RUNS:-} == true ]] ;;
    emu_desktop) [[ ${EMU_DESKTOP_RUNS:-} == true ]] ;;
    *) false ;;
  esac
}

[[ ${SIMEE_MAC_POOL_ENABLED:-} == true ]] || all_hosted 'the SIMEE_MAC_POOL_ENABLED variable is not "true".'
[[ ${ELIGIBLE:-} == true ]] || all_hosted 'only pushes to main and the owner'\''s same-repository pull requests use the self-hosted runners.'

if [[ -z ${SIMEE_MAC_RUNNER_READ_TOKEN:-} ]]; then
  free=1
  source='static split: no SIMEE_MAC_RUNNER_READ_TOKEN secret, so one runner is assumed free'
else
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
fi

echo "mac pool: $source"
summary '## Mac pool routing' '' "$source." '' '| Job | Runs | Route |' '| --- | ---- | ----- |'
for job in "${jobs[@]}"; do
  route=hosted
  ran=no
  if runs "$job"; then
    ran=yes
    if ((free > 0)); then
      route=self-hosted
      free=$((free - 1))
    fi
  fi
  summary "| \`${job//_/-}\` | $ran | $route |"
  emit "$job" "$route"
done
