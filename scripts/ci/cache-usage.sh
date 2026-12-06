#!/usr/bin/env bash
# The repository's Actions cache usage against its 10 GB cap (#1768). At the cap GitHub evicts
# the least recently used entries, and a pull request then restores an older rust-cache entry or
# none. Prints the usage, the bytes per ref and the largest entries; warns past 8 GB, fails past
# 9.5 GB.
#
# It sums the live entry list (cache-list.sh), not `actions/cache/usage`: that answer is refreshed
# only every few minutes, so right after cache-prune.sh it still counted the entries just deleted
# beside the ones just saved, and a run that changed several keys failed at 11-12.7 GB (#1977).
#
#   scripts/ci/cache-usage.sh                 # asks the API (GH_TOKEN, GITHUB_REPOSITORY; needs `actions: read`)
#   scripts/ci/cache-usage.sh <caches.json>   # a saved `actions/caches` answer (tests)
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
warn=${CACHE_WARN_BYTES:-8000000000}
fail=${CACHE_FAIL_BYTES:-9500000000}
if [ -n "${1:-}" ]; then
  json=$(cat "$1") || exit 2
else
  json=$(bash "$here/cache-list.sh") || exit 2
fi
if ! jq -e '.actions_caches | type == "array"' <<<"$json" >/dev/null 2>&1; then
  echo "no entry list in the answer: $json" >&2
  exit 2
fi
bytes=$(jq '[.actions_caches[].size_in_bytes] | add // 0' <<<"$json")
count=$(jq '.actions_caches | length' <<<"$json")
gb=$(awk -v b="$bytes" 'BEGIN { printf "%.2f", b / 1e9 }')
echo "Actions cache: $gb GB in $count entries (warn at $warn, fail at $fail bytes)"
jq -r '.actions_caches | group_by(.ref)[]
  | "\(map(.size_in_bytes) | add / 1000000 | floor) MB\t\(length) entries\t\(.[0].ref)"' <<<"$json"
echo "Largest entries:"
jq -r '.actions_caches | sort_by(-.size_in_bytes)[:10][]
  | "\(.size_in_bytes / 1000000 | floor) MB\t\(.ref)\t\(.key)"' <<<"$json"
if [ "$bytes" -ge "$fail" ]; then
  echo "::error::the Actions cache is at $gb GB of 10: GitHub evicts the least recently used entries from here. Find the duplicate rust-cache keys (docs/development.md \"CI cache\")."
  exit 1
elif [ "$bytes" -ge "$warn" ]; then
  echo "::warning::the Actions cache is at $gb GB of 10 (warns at 8 GB): look for rust-cache keys saved twice (docs/development.md \"CI cache\")."
fi
exit 0
