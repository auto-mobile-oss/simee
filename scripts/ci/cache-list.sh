#!/usr/bin/env bash
# Prints every entry of the repository's Actions cache as one `{"actions_caches": [...]}` object,
# for cache-prune.sh and cache-usage.sh (#1977). It asks for each page by number until a short one:
# `gh api --paginate` can stop after the first page without saying so, and an entry it misses is
# one cache-prune.sh never deletes and cache-usage.sh never counts.
#
#   scripts/ci/cache-list.sh       # GH_TOKEN, GITHUB_REPOSITORY; needs `actions: read`
set -uo pipefail
repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}
per=100
pages=$(mktemp "${TMPDIR:-/tmp}/cache-list.XXXXXX") || exit 2
trap 'rm -f "$pages"' EXIT
for ((page = 1; page <= 100; page++)); do
  body=$(gh api "repos/$repo/actions/caches?per_page=$per&page=$page") || exit 2
  jq -c '.actions_caches // []' <<<"$body" >>"$pages" || exit 2
  [ "$(jq '.actions_caches // [] | length' <<<"$body")" -lt "$per" ] && break
done
jq -s -c '{actions_caches: add}' "$pages"
