#!/usr/bin/env bash
# Starts .github/workflows/x86-soak.yml from any checkout of this repository; .github/x86-soak.py lists the settings.
#   x86-soak-start.sh <name> "what: soak" ["minutes: 20"]...
# It pushes a commit with those settings as its message to the branch x86-soak/<name>, and touches no worktree.
set -euo pipefail
[ $# -ge 2 ] || {
  sed -n '2,4p' "$0"
  exit 2
}
name=$1
shift
: "${GIT_AUTHOR_EMAIL:=1414364+kaeawc@users.noreply.github.com}" "${GIT_COMMITTER_EMAIL:=$GIT_AUTHOR_EMAIL}"
export GIT_AUTHOR_EMAIL GIT_COMMITTER_EMAIL
git fetch -q origin
# A commit by its whole name: checkout takes no other.
for i in $(seq $#); do
  if [[ ${!i} =~ ^ref:\ *([0-9a-f]{7,39})$ ]]; then
    set -- "${@:1:i-1}" "ref: $(git rev-parse --verify "${BASH_REMATCH[1]}^{commit}")" "${@:i+1}"
  fi
done
tip=$(git rev-parse --verify 'origin/work/x86-soak^{commit}')
# After its own last run, so that nothing is pushed by force.
parent=$(git rev-parse -q --verify "refs/remotes/origin/x86-soak/$name" || echo "$tip")
commit=$({
  echo "x86 soak $name"
  echo
  printf '%s\n' "$@"
} | git commit-tree "$tip^{tree}" -p "$parent")
git push -q origin "$commit:refs/heads/x86-soak/$name"
echo "started: gh run list -R auto-mobile-oss/simee -w x86-soak.yml -b x86-soak/$name"
