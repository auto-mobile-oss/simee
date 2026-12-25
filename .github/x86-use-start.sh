#!/usr/bin/env bash
# Starts .github/workflows/x86-use.yml from any checkout of this repository; its header lists the settings.
#   x86-use-start.sh <name> ["rounds: 3"]...
# It pushes a commit with those settings as its message, and the tree of work/x86-use-bench, to the branch x86-use/<name>.
set -euo pipefail
name=${1:?usage: x86-use-start.sh <name> [settings...]}
shift
: "${GIT_AUTHOR_EMAIL:=1414364+kaeawc@users.noreply.github.com}" "${GIT_COMMITTER_EMAIL:=$GIT_AUTHOR_EMAIL}"
export GIT_AUTHOR_EMAIL GIT_COMMITTER_EMAIL
git fetch -q origin
tip=$(git rev-parse --verify 'origin/work/x86-use-bench^{commit}')
# After its own last run, so that nothing is pushed by force.
parent=$(git rev-parse -q --verify "refs/remotes/origin/x86-use/$name" || echo "$tip")
commit=$({
  echo "x86 use $name"
  echo
  printf '%s\n' "$@"
} | git commit-tree "$tip^{tree}" -p "$parent")
git push -q origin "$commit:refs/heads/x86-use/$name"
echo "started: gh run list -R auto-mobile-oss/simee -b x86-use/$name"
