#!/usr/bin/env bash
# Deletes the rust-cache entries a newer save has replaced (#1977). rust-cache's key is
# `v0-rust-<shared-key>-<OS>-<arch>-<environment hash>-<lockfile hash>`, so a dependency, toolchain
# or `CARGO_*` change saves a new entry beside the old one, which otherwise stays until it has
# gone 7 days unused or GitHub evicts something at the 10 GB cap. Per prefix (the key without its
# two hashes), on main's ref, this keeps the newest entry and deletes the rest. Other caches
# (rustup, chrome, the SDK and golden images) are left alone.
#
#   scripts/ci/cache-prune.sh                  # asks the API and deletes (GH_TOKEN, GITHUB_REPOSITORY; needs `actions: write`)
#   scripts/ci/cache-prune.sh <caches.json>    # a saved `actions/caches` answer: prints what it would delete (tests)
set -uo pipefail
superseded='
  [.actions_caches[]
    | select(.ref == "refs/heads/main" and (.key | test("^v0-rust-.+-[0-9a-f]+-[0-9a-f]+$")))
    | . + {prefix: (.key | sub("-[0-9a-f]+-[0-9a-f]+$"; ""))}]
  | group_by(.prefix)[]
  | sort_by(.created_at) | reverse | .[1:][]
  | "\(.id)\t\(.size_in_bytes)\t\(.key)"'
if [ -n "${1:-}" ]; then
  json=$(cat "$1") || exit 2
else
  repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}
  # --paginate prints one object per page; jq -s joins their lists.
  json=$(gh api --paginate "repos/$repo/actions/caches?per_page=100" |
    jq -s '{actions_caches: (map(.actions_caches) | add // [])}') || exit 2
fi
rows=$(jq -r "$superseded" <<<"$json") || exit 2
if [ -z "$rows" ]; then
  echo "no superseded rust-cache entries"
  exit 0
fi
freed=0
failed=0
while IFS=$'\t' read -r id size key; do
  mb=$((size / 1000000))
  if [ -n "${1:-}" ]; then
    echo "would delete $id ($mb MB) $key"
  elif gh api -X DELETE "repos/$repo/actions/caches/$id" >/dev/null; then
    echo "deleted $id ($mb MB) $key"
  else
    echo "::warning::could not delete cache $id ($key)"
    failed=$((failed + 1))
    continue
  fi
  freed=$((freed + size))
done <<<"$rows"
echo "superseded rust-cache entries: $(awk -v b="$freed" 'BEGIN { printf "%.2f", b / 1e9 }') GB"
exit $((failed > 0))
