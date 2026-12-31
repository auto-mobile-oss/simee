#!/usr/bin/env bash
# Pre-push checks for failures scripts/check.sh can't see from the branch alone:
#
# 1. lockfiles: every workspace's Cargo.lock still resolves offline (`cargo metadata --locked`).
#    The desktop/, website/ and player/ workspaces path-depend on crates/, so a new dependency in a crate
#    stales desktop/Cargo.lock even when nothing under desktop/ changed (#1157, #1145).
# 2. merge with main: when origin/main has moved past this branch's base, build the branch merged
#    with it, so two branches that each pass alone can't break main together: a signature one
#    changes and the other calls the old way (#1196 with #1197), or an exhaustive match one makes
#    and a variant the other adds (#1115 with #1194).
#
#   scripts/check-merge.sh          # both checks
#   scripts/check-merge.sh --quick  # lockfiles only
#
# The pre-push hook (.githooks/pre-push) runs it after scripts/check.sh; skip once with
# `git push --no-verify`. It fetches origin/main first; offline, the merge check says so and skips.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1
root=$PWD

quick=false
case "${1:-}" in
  --quick) quick=true ;;
  "") ;;
  *)
    echo "usage: scripts/check-merge.sh [--quick]" >&2
    exit 2
    ;;
esac

step() {
  local name=$1
  shift
  local start out
  start=$(date +%s)
  printf 'check: %-40s' "$name"
  if out=$("$@" 2>&1); then
    printf 'ok  (%ss)\n' $(($(date +%s) - start))
  else
    printf 'FAILED (%ss)\n\n%s\n\n  rerun: %s\n' $(($(date +%s) - start)) "$out" "$*"
    exit 1
  fi
}

# As in check.sh: no incremental caches on a Mac.
[[ $(uname -s) != Darwin ]] || export CARGO_INCREMENTAL="${CARGO_INCREMENTAL:-0}"
lockfile() { (cd "$1" && cargo metadata --locked --format-version 1 >/dev/null); }

step "lockfile" lockfile .
for ws in desktop website player; do
  [[ -f $ws/Cargo.toml ]] && step "lockfile ($ws)" lockfile "$ws"
done

$quick && exit 0

if ! git fetch --quiet origin main 2>/dev/null; then
  printf 'check: %-40sskipped: git fetch origin main failed (offline?)\n' "merge with main"
  exit 0
fi
if git merge-base --is-ancestor origin/main HEAD; then
  printf 'check: %-40sok  (branch already contains origin/main)\n' "merge with main"
  exit 0
fi

base=$(git merge-base HEAD origin/main)
changed=$(git diff --name-only "$base"...HEAD)
if ! command grep -qvE '\.md$|^docs/|\.png$' <<<"$changed"; then
  printf 'check: %-40sskipped: only docs changed\n' "merge with main"
  exit 0
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/simee-merge.XXXXXX")
cleanup() {
  git worktree remove --force "$tmp/tree" >/dev/null 2>&1
  rm -rf "$tmp"
}
trap cleanup EXIT

merged() {
  git worktree add --quiet --detach "$tmp/tree" HEAD &&
    git -C "$tmp/tree" -c user.name=check -c user.email=check@localhost merge --quiet --no-edit origin/main
}
step "merge with main (clean)" merged

# The repository's own target dirs: a warm build, so this costs an incremental check.
step "merge with main (workspace)" env CARGO_TARGET_DIR="$root/target" \
  cargo check --manifest-path "$tmp/tree/Cargo.toml" --workspace --all-targets --locked --quiet
if command grep -qE '^(desktop/|crates/|Cargo\.(toml|lock))' <<<"$changed$(printf '\n')$(git diff --name-only "$base" origin/main)"; then
  step "merge with main (desktop)" env CARGO_TARGET_DIR="$root/desktop/target" \
    cargo check --manifest-path "$tmp/tree/desktop/Cargo.toml" --all-targets --locked --quiet
fi
