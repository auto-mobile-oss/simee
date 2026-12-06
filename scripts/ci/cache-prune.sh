#!/usr/bin/env bash
# Deletes the Actions cache entries a newer save on main has replaced (#1977). rust-cache's key is
# `v0-rust-<shared-key>-<OS>-<arch>-<environment hash>-<lockfile hash>`, so a dependency, toolchain
# or `CARGO_*` change saves a new entry beside the old one, which otherwise stays until it has
# gone 7 days unused or GitHub evicts something at the 10 GB cap. The rust-toolchain action's
# `rustup-<channel>-<host>-<hash>` and the chrome action's `chrome-<OS>-<arch>-<version>` do the
# same when the pinned toolchain or Chrome changes. Per prefix (rust-cache's key without its two
# hashes, rustup's host, Chrome's OS and arch), on main's ref, this keeps the most recently
# created entry and deletes the rest. Created, not last accessed: a pull request still on the old
# lockfile restores the old entry, and keeping that one would delete the entry main just saved.
# Other caches (QEMU, golden images, which prune themselves) are left alone. It runs after the
# saves: in ci.yml's `cache-usage` (which waits for CI's saving jobs) and in cache-prune.yml
# (after each run on main of the other workflows that save), so a superseded entry lives minutes,
# not until the next run.
#
#   scripts/ci/cache-prune.sh                  # asks the API and deletes (GH_TOKEN, GITHUB_REPOSITORY; needs `actions: write`)
#   scripts/ci/cache-prune.sh <caches.json>    # a saved `actions/caches` answer: prints what it would delete (tests)
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
superseded='
  def prefix:
    if test("^v0-rust-.+-[0-9a-f]+-[0-9a-f]+$") then sub("-[0-9a-f]+-[0-9a-f]+$"; "")
    elif test("^rustup-.+-[^-]+-[^-]+-[^-]+-[0-9a-f]+$") then
      "rustup-" + capture("-(?<host>[^-]+-[^-]+-[^-]+)-[0-9a-f]+$").host
    elif test("^chrome-[^-]+-[^-]+-.+$") then capture("^(?<p>chrome-[^-]+-[^-]+)-").p
    else null end;
  [.actions_caches[]
    | select(.ref == "refs/heads/main")
    | . + {prefix: (.key | prefix)}
    | select(.prefix != null)]
  | group_by(.prefix)[]
  | sort_by(.created_at) | reverse | .[1:][]
  | "\(.id)\t\(.size_in_bytes)\t\(.key)"'
if [ -n "${1:-}" ]; then
  json=$(cat "$1") || exit 2
else
  repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}
  json=$(bash "$here/cache-list.sh") || exit 2
fi
rows=$(jq -r "$superseded" <<<"$json") || exit 2
if [ -z "$rows" ]; then
  echo "no superseded cache entries"
  exit 0
fi
freed=0
failed=0
while IFS=$'\t' read -r id size key; do
  mb=$((size / 1000000))
  if [ -n "${1:-}" ]; then
    echo "would delete $id ($mb MB) $key"
  elif err=$(gh api -X DELETE "repos/$repo/actions/caches/$id" 2>&1 >/dev/null); then
    echo "deleted $id ($mb MB) $key"
  elif [[ $err == *"HTTP 404"* ]]; then
    # Another run of this script (ci.yml's `cache-usage` and cache-prune.yml can overlap) got it first.
    echo "already gone $id $key"
    continue
  else
    echo "$err" >&2
    echo "::warning::could not delete cache $id ($key)"
    failed=$((failed + 1))
    continue
  fi
  freed=$((freed + size))
done <<<"$rows"
echo "superseded cache entries: $(awk -v b="$freed" 'BEGIN { printf "%.2f", b / 1e9 }') GB"
exit $((failed > 0))
