#!/usr/bin/env bash
# The repository's Actions cache usage against its 10 GB cap (#1768). At the cap GitHub evicts
# the least recently used entries, and a pull request then restores an older rust-cache entry or
# none. Prints the usage, the bytes per ref, the largest entries (with when each was last used) and
# main's bytes per family (cache-prefix.jq, the grouping cache-prune.sh keeps one entry of), and
# warns past 8 GB, naming the largest families and any holding two entries. It never
# fails on the size: a full cache costs pull requests warm builds, not correctness (owner,
# 2026-12-08). It exits non-zero only when it can't read the entry list.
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
echo "Actions cache: $gb GB in $count entries (warns at $warn bytes)"
jq -r '.actions_caches | group_by(.ref)[]
  | "\(map(.size_in_bytes) | add / 1000000 | floor) MB\t\(length) entries\t\(.[0].ref)"' <<<"$json"
echo "Largest entries:"
jq -r '.actions_caches | sort_by(-.size_in_bytes)[:10][]
  | "\(.size_in_bytes / 1000000 | floor) MB\t\(.ref)\t\(.key)\tlast used \(.last_accessed_at // "?")"' <<<"$json"
# Main's entries by family, largest first: what a pull request's restore-keys can reach, and what
# cache-prune.sh keeps one entry of. Printed always, never a warning on its own: the Gradle cache,
# the system image and golden images are over 500 MB every day.
families=$(jq -L "$here" -r 'include "cache-prefix";
  [.actions_caches[] | select(.ref == "refs/heads/main") | . + {family: (.key | prefix // "other")}]
  | group_by(.family) | map({family: .[0].family, mb: (map(.size_in_bytes) | add / 1000000 | floor),
      entries: length, used: (map(.last_accessed_at // "") | max)})
  | sort_by(-.mb)[] | "\(.mb) MB\t\(.entries) entries\t\(.family)\tlast used \(.used)"' <<<"$json")
echo "Main's entries by family:"
echo "$families"
if [ "$bytes" -ge "$warn" ]; then
  top=$(awk -F'\t' 'NR <= 3 { printf "%s%s (%s)", sep, $3, $1; sep = ", " }' <<<"$families")
  twice=$(awk -F'\t' '$2 + 0 > 1 && $3 != "other" { printf "%s%s", sep, $3; sep = ", " }' <<<"$families")
  echo "::warning::the Actions cache is at $gb GB of 10 (warns at 8 GB): GitHub evicts the least recently used entries at 10. Largest families on main: ${top:-none}. Holding more than one entry (cache-prune.sh keeps one): ${twice:-none} (docs/development.md \"CI cache\")."
fi
exit 0
