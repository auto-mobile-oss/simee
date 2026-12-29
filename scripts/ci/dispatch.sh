#!/usr/bin/env bash
# needs: gh
# Run one job of a workflow at one commit, without a push: the way to bisect or forward-fix a red
# main. It sends a repository_dispatch event, which needs only Contents write (an agent session has
# that; workflow_dispatch wants Actions write). The "Run workflow" button takes the same inputs.
#
#   scripts/ci/dispatch.sh <workflow> <jobs> [ref]
#
#   workflow  ci, windows, post-merge-desktop-linux, post-merge-desktop-windows,
#             post-merge-kvm-x86, post-merge-mac or post-merge-mediamtx: the event type the workflow listens for
#   jobs      comma-separated job ids without spaces (ci: checks, script-tests, linux, linux-tls-off,
#             linux-coverage, ondevice-android, host-app, kvm-arm64-smoke, windows, windows-openh264,
#             mac-cross-lint, windows-cross-lint, lint-test, lint-intel, emu-release; windows: from-source), or "all"
#   ref       branch, tag or commit; default: main. A short or local commit is expanded to its full SHA.
#
# A dispatched run has a concurrency group of its own, so it never cancels or waits for main's run,
# and it saves no cache. It runs the default branch's workflow file on the ref's tree: a commit
# older than a script that file calls fails at that step (docs/development.md "Running one job at a
# commit").
#
# Repository: $GH_REPO, else the `origin` remote.
set -euo pipefail

usage() {
  sed -n '/^#   scripts/,/^# Repository/p' "$0" | sed 's/^# \{0,1\}//' >&2
  exit 2
}
[[ $# -ge 2 && $# -le 3 ]] || usage
workflow=$1 jobs=$2 ref=${3:-main}

case "$workflow" in
  ci | windows | post-merge-desktop-linux | post-merge-desktop-windows | post-merge-kvm-x86 | post-merge-mac | post-merge-mediamtx) ;;
  *)
    echo "unknown workflow: $workflow" >&2
    usage
    ;;
esac
[[ "$jobs" =~ ^[a-z0-9_-]+(,[a-z0-9_-]+)*$ ]] || {
  echo "jobs: comma-separated ids, no spaces" >&2
  exit 2
}

if [[ "$ref" =~ ^[0-9a-f]{7,39}$ ]] && full=$(git rev-parse --verify --quiet "$ref^{commit}" 2>/dev/null); then
  ref=$full
fi

repo=${GH_REPO:-$(git remote get-url origin | sed -E 's#^(https://|git@)[^/:]+[/:]##; s#\.git$##')}

gh api -X POST "repos/$repo/dispatches" \
  -f event_type="$workflow" \
  -f "client_payload[jobs]=$jobs" \
  -f "client_payload[ref]=$ref" >/dev/null
echo "dispatched $workflow jobs=$jobs ref=$ref on $repo"
echo "runs: https://github.com/$repo/actions?query=event%3Arepository_dispatch"
