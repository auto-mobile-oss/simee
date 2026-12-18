#!/usr/bin/env bash
# Decides what a change reaches, for one CI job (its first step) or for the `plan` job (no job
# named): the scopes of scripts/ci-scope.py on stdout and in GITHUB_OUTPUT, `sha` (the commit
# checked out: ci-setup takes only a full id) and, with a job name, `run=true|false`: whether that
# job has work to do. Every scoped job calls this first and gates its other steps on `run`, so no
# job waits on a `plan` job for it (#4218); `plan` stays only for `lint-test`, whose skip must not
# take a Mac runner.
#
# A pull request's checkout is its merge commit, whose first parent is the base branch; a merge
# group's checkout is its head, and its base can be several commits back, so that one is fetched
# (`ci-scope.py range`). A rename lists both paths (--no-renames), and each path is judged in both
# trees (--base). Scoping fails safe: whatever ci-scope.py can't read, an unknown job name and the
# script failing outright run everything.
#
# Usage: bash scripts/ci/job-scope.sh [job]     (from the repository root, after a checkout of depth 2)
#        bash scripts/ci/job-scope.sh --decide JOB < scopes     (`run=` for the scope lines on stdin: the tests)
# Env:   GITHUB_EVENT_NAME (pull_request and merge_group skip linux-coverage), GITHUB_OUTPUT (default: stdout only), SCOPE_PY (default scripts/ci-scope.py), CHANGED_FILE
#        (a path to write the changed paths to, for scripts/ci/windows-scope.sh; empty when there is no change list).
set -uo pipefail

# decide JOB SCOPES: `true` or `false`, the scopes each job reads (the rules the jobs' own
# conditions in ci.yml carried before #4218). An unknown job runs.
decide() {
  local job=$1 scopes=$2 tests
  get() { sed -n "s/^$1=//p" <<<"$scopes" | tail -n 1; }
  is() { [[ $(get "$1") == true ]]; }
  tests=$(get tests)
  reaches() { [[ $tests == all || " $tests " == *" $1 "* ]]; }
  case $job in
    "") echo true ;;
    linux | linux-lint | linux-tls-off) is linux && echo true || echo false ;;
    # Coverage runs after the merge only (owner decision, 2026-12-18): a pull request or merge
    # group runs every test without instrumentation in `linux` instead.
    linux-coverage)
      if [[ ${GITHUB_EVENT_NAME:-} == pull_request || ${GITHUB_EVENT_NAME:-} == merge_group ]]; then
        echo false
      else
        is linux && echo true || echo false
      fi
      ;;
    ondevice-android) is ondevice && echo true || echo false ;;
    kvm-arm64-smoke) is arm64 && echo true || echo false ;;
    mac-cross-lint) { is lint || is desktop; } && echo true || echo false ;;
    windows-cross-lint) is lint && echo true || echo false ;;
    wasm) { reaches simee-core || reaches simee-body; } && echo true || echo false ;;
    *)
      echo "job-scope: unknown job '$job': running it" >&2
      echo true
      ;;
  esac
}

if [[ ${1:-} == --decide ]]; then
  echo "run=$(decide "${2:-}" "$(cat)")"
  exit 0
fi

job="${1:-}"
scope_py="${SCOPE_PY:-scripts/ci-scope.py}"
all='lint=true mac=true desktop=true desktop_mac=true emu=true streaming=true streaming_mac=true kvm=true arm64=true ondevice=true linux=true macos=true tests=all'

scopes=
range=$(python3 "$scope_py" range) || range=
if [[ -n $range ]]; then
  read -r base head <<<"$range"
  if { git cat-file -e "$base^{commit}" 2>/dev/null || git fetch --no-tags --depth=1 origin "$base"; } >&2 &&
    diff_out=$(git diff --no-renames --name-only "$base" "$head") &&
    { [[ -z ${CHANGED_FILE:-} ]] || printf '%s\n' "$diff_out" >"$CHANGED_FILE"; } &&
    scopes=$(python3 "$scope_py" changes --base "$base" <<<"$diff_out"); then
    :
  else
    scopes=
  fi
elif scopes=$(python3 "$scope_py" changes --all </dev/null); then
  :
else
  scopes=
fi
if [[ -z $scopes ]]; then
  echo "::warning::ci-scope.py failed: running every job" >&2
  scopes=$(tr ' ' '\n' <<<"$all")
fi

sha=$(git rev-parse HEAD 2>/dev/null || true)
{
  printf '%s\n' "$scopes"
  echo "sha=$sha"
  [[ -z $job ]] || echo "run=$(decide "$job" "$scopes")"
} | if [[ -n ${GITHUB_OUTPUT:-} ]]; then tee -a "$GITHUB_OUTPUT"; else cat; fi
