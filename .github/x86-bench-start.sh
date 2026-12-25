#!/usr/bin/env bash
# Starts .github/workflows/x86-bench.yml from any checkout of this repository; its header lists the settings.
#   x86-bench-start.sh <name> "refs: work/4830-seam work/x86-links" ["rounds: 5"]...
# It pushes a commit with those settings as its message to the branch x86-bench/<name>, and touches no worktree. The commit has
# the tree of work/x86-bench-smp, whose workflows run: x86-boots.yml instead when the name starts with `boots`.
set -euo pipefail
[ $# -ge 2 ] || {
  sed -n '2,5p' "$0"
  exit 2
}
name=$1
shift
: "${GIT_AUTHOR_EMAIL:=1414364+kaeawc@users.noreply.github.com}" "${GIT_COMMITTER_EMAIL:=$GIT_AUTHOR_EMAIL}"
export GIT_AUTHOR_EMAIL GIT_COMMITTER_EMAIL
git fetch -q origin
tip=$(git rev-parse --verify 'origin/work/x86-bench-smp^{commit}')
# After its own last run, so that nothing is pushed by force.
parent=$(git rev-parse -q --verify "refs/remotes/origin/x86-bench/$name" || echo "$tip")
commit=$({
  echo "x86 bench $name"
  echo
  printf '%s\n' "$@"
} | git commit-tree "$tip^{tree}" -p "$parent")
git push -q origin "$commit:refs/heads/x86-bench/$name"
echo "started: gh run list -R auto-mobile-oss/simee -b x86-bench/$name"
