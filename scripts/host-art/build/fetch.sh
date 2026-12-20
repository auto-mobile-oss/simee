#!/usr/bin/env bash
# Fetches the AOSP sources host ART builds from, at the tag in sources.txt, into an AOSP-shaped
# tree, and applies simee's patches.
#
#   scripts/host-art/build/fetch.sh <dir>
#
# <dir>/<repo> holds a shallow clone per line of sources.txt, in AOSP's layout (real directories,
# not symlinks: some sources include "../../external/..." relative to their own path), which
# gen.py reads. A clone already at the pinned commit is kept. Patches in
# patches/<repo path with / as _>.patch, then patches/<that name>.*.patch, apply with `git apply`
# once each (stamps mark them). A third
# field on a sources.txt line names the remote when it isn't platform/<repo path>.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
dir=${1:?usage: fetch.sh <dir>}
mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
tag=$(sed -n 's/^tag //p' "$here/sources.txt")
base=$(sed -n 's/^base //p' "$here/sources.txt")

grep -v '^\(#\|tag \|base \|$\)' "$here/sources.txt" | while read -r repo commit remote own_tag; do
  [[ ${remote:-} == - ]] && remote=
  name=${repo//\//_}
  src=$dir/$repo
  if [[ ! -d $src/.git ]] || [[ $(git -C "$src" rev-parse HEAD) != "$commit" ]]; then
    rm -rf "$src"
    mkdir -p "$(dirname "$src")"
    git clone -q --depth 1 --branch "${own_tag:-$tag}" "$base/${remote:-platform/$repo}" "$src" 2>/dev/null
    got=$(git -C "$src" rev-parse HEAD)
    [[ $got == "$commit" ]] || {
      echo "fetch.sh: $repo at ${own_tag:-$tag} is $got, sources.txt pins $commit" >&2
      exit 1
    }
  fi
  # <name>.patch first (its stamp is .simee-patched), then <name>.*.patch in order, each once.
  for patch in "$here/patches/$name.patch" "$here/patches/$name".*.patch; do
    [[ -f $patch ]] || continue
    stamp=$src/.simee-patched
    [[ $patch == */$name.patch ]] || stamp+=-$(basename "$patch" .patch)
    if [[ ! -f $stamp ]]; then
      git -C "$src" apply "$patch"
      touch "$stamp"
    fi
  done
done
echo "$dir"
