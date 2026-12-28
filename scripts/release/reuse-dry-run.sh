#!/usr/bin/env bash
# needs: gh git
# Which run's files a release can ship instead of building them again: prints `run=<id>`, or `run=` for "build them", with
# the reason on stderr. A release pull request's dry run builds, starts and installs every file of the release; when
# the merge has the very same source tree, a second build could only repeat that (docs/release-packages.md "Not built twice").
#
# The run has to be:
#   - of the pull request whose merge is this commit, from a release/v<version> branch of this repository into main;
#   - on that pull request's last commit, so nothing ran in it that wasn't merged;
#   - release.yml's, green as a whole, with every file of the release still there;
#   - on this commit's tree. The run built the pull request's merge with main as it was then, and noted that merge's tree
#     (the artifact `built-tree`): a main that moved in between gives another tree.
# Whatever is missing, different or unanswered means `run=`: this never fails, and never guesses.
#
# Env: VERSION, GITHUB_SHA, GITHUB_REPOSITORY, GH_TOKEN (actions: read, pull-requests: read). Run from the repo root.
set -uo pipefail

build() {
  echo "built again: $*" >&2
  echo "run="
  exit 0
}

repo=${GITHUB_REPOSITORY:-} sha=${GITHUB_SHA:-} branch=release/v${VERSION:-}
[ -n "$repo" ] && [ -n "$sha" ] && [ -n "${VERSION:-}" ] || build "GITHUB_REPOSITORY, GITHUB_SHA or VERSION is not set"
[ "$(git rev-parse HEAD 2>/dev/null)" = "$sha" ] || build "the checkout isn't $sha"
tree=$(git rev-parse 'HEAD^{tree}') || build "no tree"

export repo sha branch
head=$(gh api "repos/$repo/commits/$sha/pulls" --jq '.[] | select(.merged_at != null and .merge_commit_sha == env.sha
  and .base.ref == "main" and .head.ref == env.branch and .head.repo.full_name == env.repo) | .head.sha') ||
  build "couldn't ask GitHub for the pull request"
[[ $head =~ ^[0-9a-f]{40}$ ]] || build "no single merged pull request from $branch"

run=$(gh api "repos/$repo/actions/workflows/release.yml/runs?event=pull_request&head_sha=$head&per_page=50" --jq '[.workflow_runs[]
  | select(.status == "completed" and .conclusion == "success" and .event == "pull_request" and .head_branch == env.branch
  and .head_repository.full_name == env.repo and .path == ".github/workflows/release.yml")] | max_by(.id) | .id // empty') ||
  build "couldn't ask GitHub for the dry run"
[[ $run =~ ^[0-9]+$ ]] || build "no green dry run on $head"

names=$(gh api --paginate "repos/$repo/actions/runs/$run/artifacts?per_page=100" --jq '.artifacts[] | select(.expired | not) | .name') ||
  build "couldn't ask GitHub for run $run's files"
want=(built-tree)
for target in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu x86_64-pc-windows-msvc; do
  want+=("dist-$target" "desktop-$target")
done
for name in "${want[@]}"; do
  grep -qxF "$name" <<<"$names" || build "run $run has no $name"
done

tmp=$(mktemp -d) || build "no temporary folder"
trap 'rm -rf "$tmp"' EXIT
gh run download "$run" --repo "$repo" --name built-tree --dir "$tmp" >&2 || build "couldn't download run $run's tree"
built=$(cat "$tmp/tree" 2>/dev/null)
[ "$built" = "$tree" ] || build "run $run built the tree ${built:-(none)}, and this commit's is $tree: main moved in between"

echo "run $run built this very tree ($tree): its files ship" >&2
echo "run=$run"
