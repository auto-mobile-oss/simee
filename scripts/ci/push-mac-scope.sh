#!/usr/bin/env bash
# Says whether a push to main reaches the macOS `lint-test` job: `push_mac=true|false` on stdout
# and in GITHUB_OUTPUT. A pull request is scoped by `ci-scope.py range`; a push to main runs
# everything else, but the Mac job is the expensive one (a hosted macOS runner, about 38 minutes
# with cold caches), so on a push it runs only when the change since the last successful push run
# of CI sets one of the scopes `lint-test` reads (mac, desktop_mac, streaming_mac, ondevice). Anything
# this can't read (no last successful run, a commit that isn't fetchable, ci-scope failing) is
# `true`: scoping fails safe, as `job-scope.sh` does. Any other event prints `false`: the job's own
# condition reads the pull request scopes there.
#
# Needs `actions: read` on the token. Run by CI's `runner-scope` job from the repository root, after the checkout (depth 2).
#
# Usage: bash scripts/ci/push-mac-scope.sh
# Env:   GITHUB_EVENT_NAME, GITHUB_REPOSITORY, GH_TOKEN (actions: read), GITHUB_OUTPUT (default: stdout
#        only), SCOPE_PY (default scripts/ci-scope.py).
set -uo pipefail

emit() {
  echo "push_mac=$1"
  [[ -z ${GITHUB_OUTPUT:-} ]] || echo "push_mac=$1" >>"$GITHUB_OUTPUT"
  exit 0
}
scope_py="${SCOPE_PY:-scripts/ci-scope.py}"

[[ ${GITHUB_EVENT_NAME:-} == push ]] || emit false
# The base is the head of the last successful CI run for a push to main, not the push's `before`:
# a newer push replaces a pending run and cancels a running one, so the merges between two
# finished runs were never diffed (7b553ff replaced e2da4a6's cancelled run). Anything
# else (no run, no token, a base that isn't fetchable) runs the Mac job.
repo="${GITHUB_REPOSITORY:-}"
base=
if [[ -n $repo ]]; then
  base="$(gh api "/repos/$repo/actions/workflows/ci.yml/runs?branch=main&event=push&status=success&per_page=1" --jq '.workflow_runs[0].head_sha // empty' 2>/dev/null)"
fi
if [[ ! $base =~ ^[0-9a-f]{40}$ ]]; then
  echo "push-mac-scope: no last successful push run of CI on main: running the Mac job" >&2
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
if ! scopes="$(git diff --no-renames --name-only "$before" HEAD | python3 "$scope_py" changes --base "$before")"; then
  echo "push-mac-scope: ci-scope.py failed: running the Mac job" >&2
  emit true
fi
if grep -qE '^(mac|desktop_mac|streaming_mac|ondevice)=true$' <<<"$scopes"; then emit true; fi
emit false
