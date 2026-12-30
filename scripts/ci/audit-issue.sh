#!/usr/bin/env bash
# Opens one issue when the daily advisory audit (scripts/ci/audit.sh) finds RustSec advisories or
# could not check a lockfile, or comments on the open issue with the same title: the result, the
# advisory IDs and crates audit.sh printed, and the run's link. Never closes an issue (the owner
# does). `audit.yml`'s `report` job runs it on ubuntu-latest, only for a schedule or dispatch run
# on main (docs/development.md "Advisory audit").
#
# Usage: bash scripts/ci/audit-issue.sh
# Env:   GH_TOKEN (issues: write), GITHUB_REPOSITORY, GITHUB_RUN_ID, GITHUB_SHA,
#        AUDIT_RESULT (advisories|not-checked), AUDIT_LOG (audit.sh's output),
#        GITHUB_SERVER_URL (default https://github.com), AUDIT_ISSUE_DRY_RUN (set: print the title
#        and body, call no issue endpoint).
set -euo pipefail

: "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}" "${GITHUB_RUN_ID:?GITHUB_RUN_ID is not set}"
: "${GITHUB_SHA:?GITHUB_SHA is not set}" "${AUDIT_RESULT:?AUDIT_RESULT is not set}"
server="${GITHUB_SERVER_URL:-https://github.com}"
title='RustSec advisories in the lockfiles'
label='advisories'
run_url="$server/$GITHUB_REPOSITORY/actions/runs/$GITHUB_RUN_ID"

case $AUDIT_RESULT in
  advisories) what="The daily audit found advisories." ;;
  not-checked) what="The daily audit could not check at least one lockfile (a config or network failure, not an advisory): see the log." ;;
  *)
    echo "audit-issue: result '$AUDIT_RESULT' needs no issue" >&2
    exit 0
    ;;
esac

body="$what

\`\`\`
${AUDIT_LOG:-no log}
\`\`\`

- Run: $run_url
- Commit: $GITHUB_SHA

Update the crate or add an \`ignore\` with a reason to \`deny.toml\` (docs/development.md \"Advisory audit\"). A clean run closes nothing: close this issue once \`scripts/ci/audit.sh\` is clean."

if [[ -n ${AUDIT_ISSUE_DRY_RUN:-} ]]; then
  printf '%s\n\n%s\n' "$title" "$body"
  exit 0
fi
: "${GH_TOKEN:?GH_TOKEN is not set}"

existing="$(gh issue list --repo "$GITHUB_REPOSITORY" --state open --search "\"$title\" in:title" --json number,title --limit 20 |
  jq -r --arg t "$title" '[.[] | select(.title == $t)] | sort_by(.number) | first | .number // empty')"
if [[ -n $existing ]]; then
  gh issue comment "$existing" --repo "$GITHUB_REPOSITORY" --body "Still failing.

$body"
  echo "commented on #$existing"
else
  gh label create "$label" --repo "$GITHUB_REPOSITORY" --color B60205 --description 'The daily RustSec audit found advisories' >/dev/null 2>&1 || true
  gh issue create --repo "$GITHUB_REPOSITORY" --title "$title" --label "$label" --body "$body" ||
    gh issue create --repo "$GITHUB_REPOSITORY" --title "$title" --body "$body"
fi
