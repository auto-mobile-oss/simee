#!/usr/bin/env bash
# Tests for .githooks/pre-push (#3971): git runs the hook with GIT_DIR set to the pushing
# worktree's git directory, and `git -C <scratch>` doesn't override it, so a check that commits in
# a scratch repository would commit to the pushing branch. The checks here are stubs that commit
# in another repository; the branch, origin/main and core.bare must not change. Needs only bash and git.
#
#   scripts/test-pre-push.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
hook=$here/../.githooks/pre-push
work=$(mktemp -d "${TMPDIR:-/tmp}/test-pre-push.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
# The test's own git must not read the caller's repository or user config.
# shellcheck disable=SC2046 # a list of variable names
unset $(git rev-parse --local-env-vars)
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
g() { git "$@"; }

g init -q --bare "$work/remote.git"
g init -q -b main "$work/repo"
g -C "$work/repo" remote add origin "$work/remote.git"
mkdir -p "$work/repo/.githooks" "$work/repo/scripts"
cp "$hook" "$work/repo/.githooks/pre-push"
# Stub checks: each commits in a scratch repository named by $SCRATCH, as check-merge.sh and
# test-lint.sh do, and leaves a marker so the test knows the hook ran them. check-merge.sh's
# stub also moves origin/main and sets core.bare there, as test-lint.sh's fixture did.
cat >"$work/repo/scripts/check.sh" <<'S'
#!/usr/bin/env bash
git -C "$SCRATCH" commit -q --allow-empty -m "stub check" && touch "$SCRATCH/../ran-check.sh"
S
cat >"$work/repo/scripts/check-merge.sh" <<'S'
#!/usr/bin/env bash
git -C "$SCRATCH" commit -q --allow-empty -m "stub check-merge" &&
  git -C "$SCRATCH" update-ref refs/remotes/origin/main HEAD &&
  git -C "$SCRATCH" config core.bare true &&
  touch "$SCRATCH/../ran-check-merge.sh"
S
chmod +x "$work/repo/scripts/check.sh" "$work/repo/scripts/check-merge.sh"
g -C "$work/repo" add -A
g -C "$work/repo" commit -q -m base
g -C "$work/repo" push -q origin main
g -C "$work/repo" fetch -q origin

g init -q -b main "$work/scratch"
g -C "$work/scratch" commit -q --allow-empty -m init

g -C "$work/repo" worktree add -q -b feature "$work/wt"
g -C "$work/wt" commit -q --allow-empty -m work
g -C "$work/wt" config core.hooksPath .githooks
before_head=$(git -C "$work/wt" rev-parse HEAD)
before_main=$(git -C "$work/repo" rev-parse origin/main)
before_scratch=$(git -C "$work/scratch" rev-parse HEAD)
before_bare=$(git -C "$work/repo" config --get core.bare)

if SCRATCH=$work/scratch git -C "$work/wt" push -q origin feature >"$work/out" 2>&1; then
  pushed=ok
else
  cat "$work/out" >&2
  pushed=no
fi
check "the push succeeds" "$pushed"
check "check.sh and check-merge.sh ran" "$([ -e "$work/ran-check.sh" ] && [ -e "$work/ran-check-merge.sh" ] && echo ok || echo no)"
check "the scratch repository got the stubs' commits" "$([ "$(git -C "$work/scratch" rev-parse HEAD)" != "$before_scratch" ] && echo ok || echo no)"
check "the pushing branch didn't move" "$([ "$(git -C "$work/wt" rev-parse HEAD)" = "$before_head" ] && echo ok || echo no)"
check "origin/main didn't move" "$([ "$(git -C "$work/repo" rev-parse origin/main)" = "$before_main" ] && echo ok || echo no)"
check "core.bare didn't change" "$([ "$(git -C "$work/repo" config --get core.bare)" = "$before_bare" ] && echo ok || echo no)"
check "the remote got the branch" "$([ "$(git -C "$work/remote.git" rev-parse feature)" = "$before_head" ] && echo ok || echo no)"

[ "$fails" -eq 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
