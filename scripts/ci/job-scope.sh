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
# Env:   GITHUB_EVENT_NAME (pull_request and merge_group skip linux-coverage), MEK_JOBS (the jobs mek owns on a
#        pull request, comma-separated: they don't run), GITHUB_OUTPUT (default: stdout only), SCOPE_PY (default scripts/ci-scope.py), CHANGED_FILE
#        (a path to write the changed paths to, for scripts/ci/windows-scope.sh; empty when there is no change list),
#        RUST_DIFF_FILE (a path to write the diff of crates/ and apps/ Rust files to, for the same script).
#        A job mek owns that has a report (below) also reads GH_TOKEN, GITHUB_REPOSITORY, HEAD_SHA (the pull request's head),
#        MEK_REPORT_WAIT (seconds to wait for mek's check, default 900) and MEK_CHECK (default scripts/ci/mek-check.sh).
#        bash scripts/ci/job-scope.sh --mek-verdict    prints `true` when `ci-ok` must take mek's whole verdict: MEK_JOBS names
#        a job with no report (or `all`); `false` when it is empty or every job in it has its own check.
set -uo pipefail

# Whether mek (tinkworks/mek#161) owns JOB here: on a pull request, the jobs the repository variable
# MEK_JOBS names (comma-separated, ci.yml's `env`; `all` for every one) skip their steps, and `ci-ok` takes mek's verdict for them.
# A push, a merge group and a dispatch still run them.
owned() { [[ ${GITHUB_EVENT_NAME:-} == pull_request && -n $1 && (",${MEK_JOBS:-}," == *",$1,"* || ",${MEK_JOBS:-}," == *",all,"*) ]]; }

# The jobs mek reports on their own: JOB's `report:` name in mek/pull-request.js, the check `mek / <name>` that mek
# posts the moment that job ends (tinkworks/mek#455). This is the one place that maps a job to its check; a job not
# here has no check of its own, and `ci-ok` takes mek's verdict (the check `mek`, every job of the pipeline) for it.
report() {
  case $1 in
    ondevice-android) echo ondevice-android ;;
    *) ;;
  esac
}

# The jobs `mek-route` answers for (scripts/ci/mek-route.sh): it waited for mek's checks before JOB could start, so a
# JOB that starts is one mek had no answer for, and it runs as if mek didn't own it.
routed() { [[ -n $1 && -n $(bash "$(dirname "${BASH_SOURCE[0]}")/mek-route.sh" --checks "$1") ]]; }

# Whether `ci-ok` must take mek's whole verdict: MEK_JOBS hands over a job with no report of its own, or `all`.
verdict_needed() {
  local j
  [[ -n ${MEK_JOBS:-} ]] || return 1
  for j in ${MEK_JOBS//,/ }; do
    [[ $j == all ]] || { [[ -z $(report "$j") ]] && ! routed "$j"; } && return 0
  done
  return 1
}

# decide JOB SCOPES: `true` or `false`, the scopes each job reads (the rules the jobs' own
# conditions in ci.yml carried before #4218). An unknown job runs. A job mek owns doesn't, unless mek reports it
# on its own: that job's steps stay on for the scope, and the end of this file asks mek's check whether they can go.
decide() {
  local job=$1 scopes=$2 tests
  if owned "$job" && [[ -z $(report "$job") ]] && ! routed "$job"; then
    echo false
    return
  fi
  get() { sed -n "s/^$1=//p" <<<"$scopes" | tail -n 1; }
  is() { [[ $(get "$1") == true ]]; }
  tests=$(get tests)
  reaches() { [[ $tests == all || " $tests " == *" $1 "* ]]; }
  case $job in
    "") echo true ;;
    linux | linux-host | linux-lint | linux-tls-off) is linux && echo true || echo false ;;
    # Coverage runs after the merge only (owner decision, 2026-12-18): a pull request or merge
    # group runs every test without instrumentation in `linux` instead.
    linux-coverage)
      if [[ ${GITHUB_EVENT_NAME:-} == pull_request || ${GITHUB_EVENT_NAME:-} == merge_group ]]; then
        echo false
      else
        is linux && echo true || echo false
      fi
      ;;
    # host_app's end-to-end tests are a step of it, and start the Playground it builds.
    ondevice-android) { is ondevice || is host_app; } && echo true || echo false ;;
    kvm-arm64-smoke) is arm64 && echo true || echo false ;;
    mac-cross-lint) { is lint || is desktop; } && echo true || echo false ;;
    windows-cross-lint) is lint && echo true || echo false ;;
    checks | script-tests) echo true ;; # They run on every change.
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

if [[ ${1:-} == --mek-verdict ]]; then
  verdict_needed && echo true || echo false
  exit 0
fi

job="${1:-}"
scope_py="${SCOPE_PY:-scripts/ci-scope.py}"
all='lint=true mac=true desktop=true desktop_mac=true emu=true streaming=true streaming_mac=true kvm=true arm64=true ondevice=true host_app=true linux=true macos=true tests=all'

scopes=
range=$(python3 "$scope_py" range) || range=
if [[ -n $range ]]; then
  read -r base head <<<"$range"
  if { git cat-file -e "$base^{commit}" 2>/dev/null || git fetch --no-tags --depth=1 origin "$base"; } >&2 &&
    diff_out=$(git diff --no-renames --name-only "$base" "$head") &&
    { [[ -z ${CHANGED_FILE:-} ]] || printf '%s\n' "$diff_out" >"$CHANGED_FILE"; } &&
    { [[ -z ${RUST_DIFF_FILE:-} ]] || git diff -M -U0 "$base" "$head" -- 'crates/*.rs' 'apps/*.rs' >"$RUST_DIFF_FILE"; } &&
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
run=
[[ -z $job ]] || run=$(decide "$job" "$scopes")
rc=0
# A job mek owns and reports (tinkworks/mek#455): when the change reaches it, its result is mek's own check. A passed
# check (success, neutral when mek's `when` skipped it) means the steps are not needed; a red one is red, never a
# fallback; no finished check in MEK_REPORT_WAIT seconds (mek down, slow, or never made the call) runs the job here,
# so a mek that is late costs time and never a red `ci-ok`.
if owned "$job" && [[ -n $(report "$job") && $run == true ]]; then
  name=$(report "$job")
  mek_rc=0
  MEK_WAIT=${MEK_REPORT_WAIT:-900} bash "${MEK_CHECK:-scripts/ci/mek-check.sh}" "$name" >&2 || mek_rc=$?
  case $mek_rc in
    0)
      echo "::notice::mek ran $job (its check mek / $name passed): the steps are skipped" >&2
      run=false
      ;;
    3) echo "::warning::mek posted no finished check mek / $name: running $job here" >&2 ;;
    *)
      echo "::error::mek ran $job and its check mek / $name is red: no fallback, see that check" >&2
      run=false rc=1
      ;;
  esac
elif owned "$job" && ! routed "$job"; then
  echo "::notice::mek owns $job on pull requests (MEK_JOBS): its steps are skipped and ci-ok takes mek's verdict" >&2
fi
{
  printf '%s\n' "$scopes"
  echo "sha=$sha"
  [[ -z $job ]] || echo "run=$run"
} | if [[ -n ${GITHUB_OUTPUT:-} ]]; then tee -a "$GITHUB_OUTPUT"; else cat; fi
exit "$rc"
