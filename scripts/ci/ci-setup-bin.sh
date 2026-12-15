#!/usr/bin/env bash
# Prints the path of tinkworks/ci-setup's binary for a Linux x86_64 runner, downloaded from the
# release below and checked against its SHA-256 (#4251). For the steps that need `ci-setup prune`
# while a job still gets its checkout and cache from other actions.
#
#   scripts/ci/ci-setup-bin.sh <dir>     # extracts into <dir>, prints <dir>/ci-setup
#
# The version and the digest move together with the pin of the action in ci.yml (the release
# asset's digest: `gh release view <tag> --repo tinkworks/ci-setup --json assets`).
set -euo pipefail
version=0.3.4
sha256=54ada5c6e020c355872ebd1f79d1d36e327a9e3097495c807c584713d4480e5b
dir=${1:?usage: ci-setup-bin.sh <dir>}
mkdir -p "$dir"
archive="$dir/ci-setup.tar.gz"
curl --fail --silent --show-error --location --retry 3 --max-time 60 \
  -o "$archive" \
  "https://github.com/tinkworks/ci-setup/releases/download/v$version/ci-setup-x86_64-unknown-linux-musl-v$version.tar.gz"
echo "$sha256  $archive" | sha256sum --check --status || {
  echo "ci-setup-bin.sh: $archive does not match the pinned SHA-256" >&2
  exit 1
}
tar -xzf "$archive" -C "$dir" ci-setup
echo "$dir/ci-setup"
