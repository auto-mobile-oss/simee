#!/usr/bin/env bash
# Says whether what was merged to main reaches the macOS `lint-test` job: `push_mac=true|false` on
# stdout and in GITHUB_OUTPUT. A pull request is scoped by `ci-scope.py range`; the Mac job is the
# expensive one (a hosted macOS runner, about 38 minutes with cold caches), so main's run, at most one an hour
# (#5627, mac-hour-wait.sh), starts it only when the change since the last successful run of
# the post-merge Mac workflow sets one of the scopes `lint-test` reads (mac, desktop_mac, streaming_mac, ondevice). Anything
# this can't read (no last successful run, a commit that isn't fetchable, ci-scope failing) is
# `true`: scoping fails safe, as `job-scope.sh` does. Any event but `push` and `schedule` prints `false`: the
# job's own condition reads the pull request scopes there. So does an hour whose commit already failed
# here: running it again tells nothing new, and re-running the failed run stays possible.
#
# Needs `actions: read` on the token. Run by `post-merge-mac.yml`'s `scope` job from the repository root, after the checkout (depth 2).
#
# Usage: bash scripts/ci/push-mac-scope.sh
# Env:   GITHUB_EVENT_NAME, GITHUB_REPOSITORY, MAC_WORKFLOW (default post-merge-mac.yml), GH_TOKEN (actions: read), GITHUB_OUTPUT (default: stdout
#        only), SCOPE_PY (default scripts/ci-scope.py).
set -uo pipefail

# Every scope `lint-test` reads goes to GITHUB_OUTPUT too (before `push_mac`, the last line), so
# the post-merge Mac run is scoped like a pull request: the crates the pushed range reaches. A
# range this can't read runs everything.
all_scopes='lint=true
mac=true
desktop_mac=true
streaming_mac=true
ondevice=true
tests=all'
scopes=$all_scopes
emit() {
  echo "push_mac=$1"
  if [[ -n ${GITHUB_OUTPUT:-} ]]; then
    printf '%s\n' "$scopes" >>"$GITHUB_OUTPUT"
    echo "push_mac=$1" >>"$GITHUB_OUTPUT"
  fi
  exit 0
}
scope_py="${SCOPE_PY:-scripts/ci-scope.py}"

[[ ${GITHUB_EVENT_NAME:-} == @(push|schedule) ]] || emit false
# The base is the head of the last successful hourly run, so every merge since is diffed, those of a
# failed or cancelled run included. A run that skipped the Mac job because its commit had failed
# before also ends in success: a commit with a failed run is never the base. Anything
# else (no run, no token, a base that isn't fetchable) runs the Mac job.
repo="${GITHUB_REPOSITORY:-}"
base=
if [[ -n $repo ]]; then
  runs="$(gh api "/repos/$repo/actions/workflows/${MAC_WORKFLOW:-post-merge-mac.yml}/runs?branch=main&status=completed&per_page=100" --jq '.workflow_runs[] | select(.event == "push" or .event == "schedule") | "\(.conclusion) \(.head_sha)"' 2>/dev/null)" || runs=
  failed="$(sed -n 's/^failure //p' <<<"$runs")"
  if [[ -n $failed ]] && grep -qxF "$(git rev-parse HEAD)" <<<"$failed"; then
    echo "push-mac-scope: this commit already failed here: not running it again" >&2
    emit false
  fi
  while read -r conclusion sha; do
    if [[ $conclusion == success ]] && ! grep -qxF "$sha" <<<"$failed"; then
      base=$sha
      break
    fi
  done <<<"$runs"
fi
if [[ ! $base =~ ^[0-9a-f]{40}$ ]]; then
  echo "push-mac-scope: no last successful hourly run on main: running the Mac job" >&2
  emit true
fi
if ! git cat-file -e "$base^{commit}" 2>/dev/null; then
  git fetch --no-tags --depth=1 origin "$base" >&2 2>&1 || {
    echo "push-mac-scope: can't fetch $base: running the Mac job" >&2
    emit true
  }
fi
before=$base
set -o pipefail
if ! changed="$(git diff --no-renames --name-only "$before" HEAD | python3 "$scope_py" changes --base "$before")"; then
  echo "push-mac-scope: ci-scope.py failed: running the Mac job" >&2
  emit true
fi
scopes=$changed
if grep -qE '^(mac|desktop_mac|streaming_mac|ondevice)=true$' <<<"$scopes"; then emit true; fi
emit false
