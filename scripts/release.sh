#!/usr/bin/env bash
# Open a release PR: bump the workspace version (and the `=X` pins on the internal crates), date
# the CHANGELOG's Unreleased section, push a release/vX.Y.Z branch from origin/main and open the
# PR. The PR runs .github/workflows/release.yml as a dry run (every target built and packaged,
# the macOS binaries launched on macOS 15, nothing uploaded); merge it once that passes. Merging
# runs the workflow for real: it builds the binaries, publishes the crates to crates.io and
# creates the tag and GitHub release.
#   scripts/release.sh 0.2.0
# It stops first if a publishable crate is not on crates.io yet (scripts/check-new-crates.sh).
set -euo pipefail
new="${1:?usage: scripts/release.sh <version>}"
[[ "$new" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$ ]] || {
  echo "not a semver version: $new" >&2
  exit 1
}
cd "$(dirname "$0")/.."
[ -z "$(git status --porcelain)" ] || {
  echo "working tree not clean" >&2
  exit 1
}

# A crate new to crates.io needs a manual first publish before CI can publish it (#1430).
scripts/check-new-crates.sh

git fetch -q origin main --tags
git rev-parse -q --verify "refs/tags/v$new" >/dev/null && {
  echo "v$new already exists" >&2
  exit 1
}
branch="release/v$new"
git switch -q -c "$branch" origin/main

old="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
# workspace.package.version and the `version = "=X"` pins on the internal path dependencies.
sed -i.bak -e "s/^version = \"$old\"$/version = \"$new\"/" -e "s/version = \"=$old\"/version = \"=$new\"/" Cargo.toml
rm Cargo.toml.bak
# The desktop's own workspace: what its About, Info.plist and Windows file properties show.
sed -i.bak -e "s/^version = \"$old\"$/version = \"$new\"/" desktop/Cargo.toml
rm desktop/Cargo.toml.bak
# The release each client installs (docs/clients.md).
sed -i.bak -e "s/^VERSION = \"$old\"$/VERSION = \"$new\"/" clients/python/src/simee/install.py
sed -i.bak -e "s/^const Version = \"$old\"$/const Version = \"$new\"/" clients/go/*.go
# The Python client's own version is that VERSION, which its lock file repeats.
sed -i.bak -e "s/^version = \"$old\"$/version = \"$new\"/" clients/python/pyproject.toml
sed -i.bak -e "/^name = \"simee\"$/{n;s/^version = \"$old\"$/version = \"$new\"/;}" clients/python/uv.lock
rm clients/python/src/simee/install.py.bak clients/go/*.go.bak clients/python/pyproject.toml.bak clients/python/uv.lock.bak
# The web player: its wasm modules and its npm package, whose lock file repeats the version twice.
sed -i.bak -e "s/^version = \"$old\"$/version = \"$new\"/" player/Cargo.toml
sed -i.bak -e "1,/^}/s/^  \"version\": \"$old\",$/  \"version\": \"$new\",/" player/js/package.json
sed -i.bak -e "1,10s/\"version\": \"$old\",$/\"version\": \"$new\",/" player/js/package-lock.json
sed -i.bak -e "s/^export const VERSION = \"$old\";$/export const VERSION = \"$new\";/" player/js/src/modules.ts
rm player/Cargo.toml.bak player/js/package.json.bak player/js/package-lock.json.bak player/js/src/modules.ts.bak
cargo update --workspace --offline
# The desktop, website and player workspaces depend on the crates by path: resolving each records their
# new version.
(cd desktop && cargo metadata --offline --format-version 1 >/dev/null)
(cd website && cargo metadata --offline --format-version 1 >/dev/null)
(cd player && cargo metadata --offline --format-version 1 >/dev/null)
(cd tear && cargo metadata --offline --format-version 1 >/dev/null)

# "## [Unreleased]" keeps its heading; its entries move under the new version.
python3 scripts/release-changelog.py "$new" "$(date +%Y-%m-%d)"

git commit -qam "release: v$new"
git push -q -u origin "$branch"
# GitHub refuses a pull request body over 65,536 characters.
notes="$(python3 scripts/release-changelog.py notes "$new" 60000)"
gh pr create --base main --head "$branch" --title "release: v$new" \
  --body "Bumps the workspace to $new. Merging publishes the crates to crates.io and creates the v$new tag and GitHub release.

Merge once this PR's Release dry run passes: it builds and packages every target and launches the macOS binaries on macOS 15, and nothing is uploaded.

$notes"
echo "Wait for the Release workflow's dry run on this PR (every target built, the macOS binaries launched on macOS 15) before merging: gh pr checks $branch --watch"
