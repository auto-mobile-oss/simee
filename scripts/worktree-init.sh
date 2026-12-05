#!/usr/bin/env bash
# Seed a new git worktree's target dirs by APFS clone from a donor checkout (#1771), so its first
# build reuses the donor's compiled dependencies instead of repeating them:
#
#   git worktree add ../wt -b work/x && scripts/worktree-init.sh ../wt
#   scripts/worktree-init.sh ../wt --from ../other-checkout   # donor (default: the main checkout)
#   scripts/worktree-init.sh ../wt --dry-run                  # say what would be cloned
#
# For the root workspace and for desktop/ (its own workspace), the donor's
# target/debug/{deps,build,.fingerprint} are cloned with `cp -c` (clonefile: no disk until a file
# changes; `incremental/` is left out). The fingerprints of the workspace's own packages (members and path dependencies) and build-script
# outputs are then removed: cargo trusts mtimes for path crates, so a cloned member fingerprint
# newer than the new checkout's sources would report Fresh and skip a real edit. Registry and git
# dependencies stay Fresh, which is the saving.
#
# Run it once, right after `git worktree add`: it refuses a worktree that already has a target
# dir. Where `cp -c` can't clone (not macOS, or not APFS) it seeds nothing and exits 0.
set -uo pipefail

usage() {
  echo "usage: scripts/worktree-init.sh <worktree> [--from <donor checkout>] [--dry-run]" >&2
  exit 2
}

dest=
donor=
dry=0
while [[ $# -gt 0 ]]; do
  case $1 in
    --from)
      [[ $# -ge 2 ]] || usage
      donor=$2
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    -*) usage ;;
    *)
      [[ -z $dest ]] || usage
      dest=$1
      shift
      ;;
  esac
done
[[ -n $dest ]] || usage

die() {
  echo "worktree-init: $*" >&2
  exit 1
}

[[ -d $dest ]] || die "$dest is not a directory"
dest=$(cd "$dest" && pwd -P) || exit 1
dest_common=$(git -C "$dest" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) ||
  die "$dest is not a git worktree"
if [[ -z $donor ]]; then
  # The first entry of `git worktree list` is the main checkout.
  donor=$(git -C "$dest" worktree list --porcelain | sed -n '1s/^worktree //p')
fi
[[ -d $donor ]] || die "donor $donor is not a directory"
donor=$(cd "$donor" && pwd -P) || exit 1
donor_common=$(git -C "$donor" rev-parse --path-format=absolute --git-common-dir 2>/dev/null) ||
  die "donor $donor is not a git checkout"
[[ $dest_common == "$donor_common" ]] || die "$donor and $dest are not worktrees of one repository"
[[ $dest != "$donor" ]] || die "the worktree and the donor are the same directory"

# Refuse before anything is written, so a half-seeded tree never comes from a refusal.
for sub in . desktop; do
  [[ ! -e $dest/$sub/target ]] || die "$dest/$sub/target exists: seed only a new worktree"
done

if [[ $(uname -s) != Darwin ]]; then
  echo "worktree-init: not macOS, nothing seeded"
  exit 0
fi

# The names of every package built from this checkout, one per line: the members and the path
# dependencies (desktop/'s workspace has one member and path-depends on the root's crates), which
# are the packages whose `source` is null. Empty if cargo can't say.
members() {
  (cd "$1" && cargo metadata --offline --format-version 1 2>/dev/null) |
    python3 -I -c 'import json,sys
for p in json.load(sys.stdin)["packages"]:
    if p.get("source") is None:
        print(p["name"])' 2>/dev/null
}

# Remove the units of package $2 under debug dir $1: `.fingerprint/<name>-<16 hex>` and
# `build/<name>-<16 hex>`. Splitting at the last `-` keeps `sim-core` from matching `sim-core-x`.
strip_member() {
  local dir=$1 name=$2 d
  for d in "$dir"/.fingerprint/"$name"-* "$dir"/build/"$name"-*; do
    [[ -e $d ]] || continue
    [[ ${d%-*} == "${d%/*}/$name" && ${d##*-} =~ ^[0-9a-f]{16}$ ]] || continue
    rm -rf "$d"
  done
}

seed() { # subdirectory of the checkout: . or desktop
  local sub=$1 src=$donor/$1/target/debug out=$dest/$1/target/debug names n part
  if [[ ! -d $src ]]; then
    echo "worktree-init: $sub: donor has no target/debug, skipped"
    return 0
  fi
  names=$(members "$dest/$sub") || names=
  if [[ -z $names ]]; then
    echo "worktree-init: $sub: cargo can't list the workspace members, skipped"
    return 0
  fi
  if [[ $dry == 1 ]]; then
    echo "worktree-init: $sub: would clone $src/{deps,build,.fingerprint} and strip $(wc -l <<<"$names" | tr -d ' ') members"
    return 0
  fi
  mkdir -p "$out"
  for part in deps build .fingerprint; do
    [[ -d $src/$part ]] || continue
    if ! cp -c -R -p "$src/$part" "$out/" 2>/dev/null; then
      echo "worktree-init: $sub: can't clone here (not APFS?), nothing seeded"
      rm -rf "$dest/$sub/target"
      return 0
    fi
  done
  while IFS= read -r n; do
    strip_member "$out" "$n"
  done <<<"$names"
  echo "worktree-init: $sub: seeded from $donor"
}

seed .
seed desktop
exit 0
