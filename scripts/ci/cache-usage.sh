#!/usr/bin/env bash
# The repository's Actions cache usage against its 10 GB cap (#1768). At the cap GitHub evicts
# the least recently used entries, and a pull request then restores an older rust-cache entry or
# none. Prints the usage and the largest entries; warns past 8 GB, fails past 9.5 GB.
#
#   scripts/ci/cache-usage.sh                 # asks the API (GH_TOKEN, GITHUB_REPOSITORY; needs `actions: read`)
#   scripts/ci/cache-usage.sh <usage.json>    # a saved `actions/cache/usage` answer (tests)
set -uo pipefail
warn=${CACHE_WARN_BYTES:-8000000000}
fail=${CACHE_FAIL_BYTES:-9500000000}
if [ -n "${1:-}" ]; then
  json=$(cat "$1") || exit 2
else
  json=$(gh api "repos/${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}/actions/cache/usage") || exit 2
fi
bytes=$(sed -n 's/.*"active_caches_size_in_bytes": *\([0-9]*\).*/\1/p' <<<"$json")
count=$(sed -n 's/.*"active_caches_count": *\([0-9]*\).*/\1/p' <<<"$json")
case $bytes in '')
  echo "no usage in the answer: $json" >&2
  exit 2
  ;;
esac
gb=$(awk -v b="$bytes" 'BEGIN { printf "%.2f", b / 1e9 }')
echo "Actions cache: $gb GB in $count entries (warn at $warn, fail at $fail bytes)"
if [ -z "${1:-}" ]; then
  gh api "repos/$GITHUB_REPOSITORY/actions/caches?per_page=100&sort=size_in_bytes&direction=desc" \
    --jq '.actions_caches[:10][] | "\(.size_in_bytes / 1000000 | floor) MB\t\(.key)"' || true
fi
if [ "$bytes" -ge "$fail" ]; then
  echo "::error::the Actions cache is at $gb GB of 10: GitHub evicts the least recently used entries from here. Find the duplicate rust-cache keys (docs/development.md \"CI cache\")."
  exit 1
elif [ "$bytes" -ge "$warn" ]; then
  echo "::warning::the Actions cache is at $gb GB of 10 (warns at 8 GB): look for rust-cache keys saved twice (docs/development.md \"CI cache\")."
fi
exit 0
