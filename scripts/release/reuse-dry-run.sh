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
#   - on this commit's tree, by git and not by the run's own word. The run built the pull request's last commit merged with
#     main as it was then. When that last commit already contains the main this commit was merged into (its parent), it
#     contains every earlier main too, so each such merge is that last commit's own tree; and that tree has to be this one's.
#     A release branch that main has moved past is built again.
# Whatever is missing, different or unanswered means `run=`: this never fails, and never guesses.
#
# Env: VERSION, GITHUB_SHA, GITHUB_REPOSITORY, GH_TOKEN (contents, actions and pull-requests: read). Run from the repo root.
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
parent=$(git rev-parse 'HEAD^1') || build "no parent: a checkout of depth 1?"

# For the `--jq` programs; not `repo` and the like, which a `gh` wrapper may have variables of its own for.
export REUSE_REPO=$repo REUSE_SHA=$sha REUSE_BRANCH=$branch
head=$(gh api "repos/$repo/commits/$sha/pulls" --jq '.[] | select(.merged_at != null and .merge_commit_sha == env.REUSE_SHA
  and .base.ref == "main" and .head.ref == env.REUSE_BRANCH and .head.repo.full_name == env.REUSE_REPO) | .head.sha') ||
  build "couldn't ask GitHub for the pull request"
[[ $head =~ ^[0-9a-f]{40}$ ]] || build "no single merged pull request from $branch"

behind=$(gh api "repos/$repo/compare/$parent...$head" --jq .behind_by) || build "couldn't ask GitHub whether $head contains $parent"
[ "$behind" = 0 ] || build "main moved past the pull request: $head doesn't contain $parent"
built=$(gh api "repos/$repo/git/commits/$head" --jq .tree.sha) || build "couldn't ask GitHub for $head's tree"
[ "$built" = "$tree" ] || build "$head has the tree ${built:-(none)}, and this commit $tree"

run=$(gh api "repos/$repo/actions/workflows/release.yml/runs?event=pull_request&head_sha=$head&per_page=50" --jq '[.workflow_runs[]
  | select(.status == "completed" and .conclusion == "success" and .event == "pull_request" and .head_branch == env.REUSE_BRANCH
  and .head_repository.full_name == env.REUSE_REPO and .path == ".github/workflows/release.yml")] | max_by(.id) | .id // empty') ||
  build "couldn't ask GitHub for the dry run"
[[ $run =~ ^[0-9]+$ ]] || build "no green dry run on $head"

names=$(gh api --paginate "repos/$repo/actions/runs/$run/artifacts?per_page=100" --jq '.artifacts[] | select(.expired | not) | .name') ||
  build "couldn't ask GitHub for run $run's files"
want=(oci-image) # kept 7 days, the others 90
for target in aarch64-apple-darwin x86_64-apple-darwin aarch64-unknown-linux-gnu x86_64-unknown-linux-gnu x86_64-pc-windows-msvc; do
  want+=("dist-$target" "desktop-$target")
done
for name in "${want[@]}"; do
  grep -qxF "$name" <<<"$names" || build "run $run has no $name"
done

echo "run $run built this very tree ($tree): its files ship" >&2
echo "run=$run"
