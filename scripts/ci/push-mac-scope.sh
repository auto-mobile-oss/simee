#!/usr/bin/env bash
# Says whether a push to main reaches the macOS `lint-test` job: `push_mac=true|false` on stdout
# and in GITHUB_OUTPUT. A pull request is scoped by `ci-scope.py range`; a push to main runs
# everything else, but the Mac job is the expensive one (a hosted macOS runner, about 38 minutes
# with cold caches), so on a push it runs only when the change since the push's `before` commit
# sets one of the scopes `lint-test` reads (mac, desktop_mac, streaming_mac, ondevice). Anything
# this can't read (no payload, a new branch, a commit that isn't fetchable, ci-scope failing) is
# `true`: scoping fails safe, as `plan` does. Any other event prints `false`: the job's own
# condition reads the pull request scopes there.
#
# Run by CI's `plan` job from the repository root, after the checkout (depth 2).
#
# Usage: bash scripts/ci/push-mac-scope.sh
# Env:   GITHUB_EVENT_NAME, GITHUB_EVENT_PATH (the push payload), GITHUB_OUTPUT (default: stdout
#        only), SCOPE_PY (default scripts/ci-scope.py).
set -uo pipefail

emit() {
  echo "push_mac=$1"
  [[ -z ${GITHUB_OUTPUT:-} ]] || echo "push_mac=$1" >>"$GITHUB_OUTPUT"
  exit 0
}
scope_py="${SCOPE_PY:-scripts/ci-scope.py}"

[[ ${GITHUB_EVENT_NAME:-} == push ]] || emit false
before="$(jq -r '.before // empty' "${GITHUB_EVENT_PATH:-/dev/null}" 2>/dev/null)"
if [[ ! $before =~ ^[0-9a-f]{40}$ || $before =~ ^0+$ ]]; then
  echo "push-mac-scope: no usable 'before' commit: running the Mac job" >&2
  emit true
fi
if ! git cat-file -e "$before^{commit}" 2>/dev/null; then
  git fetch --no-tags --depth=1 origin "$before" >&2 2>&1 || {
    echo "push-mac-scope: can't fetch $before: running the Mac job" >&2
    emit true
  }
fi
set -o pipefail
if ! scopes="$(git diff --no-renames --name-only "$before" HEAD | python3 "$scope_py" changes --base "$before")"; then
  echo "push-mac-scope: ci-scope.py failed: running the Mac job" >&2
  emit true
fi
if grep -qE '^(mac|desktop_mac|streaming_mac|ondevice)=true$' <<<"$scopes"; then emit true; fi
emit false
