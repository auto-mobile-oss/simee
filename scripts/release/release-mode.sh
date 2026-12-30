#!/usr/bin/env bash
# The release workflow's mode for this event (#4136): prints `version=`, `mode=`, `mac=`, `build=` and
# `install=` lines on stdout (the workflow appends them to $GITHUB_OUTPUT), notes on stderr.
#   release: build, package and upload. dry-run: build and package only. skip: nothing to do.
#   profile: a pull request that changes how Linux x86_64's `emu` gets its profile and nothing else of the release: the
#   `profile` job alone, which makes and tests one, and no Mac.
#   mac: false only for a pull request that isn't a release (#5627).
#   build, install: the matrices of the jobs that build a target and that install it, as JSON.
# A failed GitHub API call is an error (exit 1), never `release`: an already-tagged version must not
# be rebuilt and its files replaced because a lookup returned a 502 or hit a rate limit.
# Known gap: a version that went down to a lower one without a tag still gives `release`; that is
# left to release-plan (#4136).
#
# Env: EVENT, REF_TYPE, REF_NAME, HEAD_REF, GITHUB_REPOSITORY, GH_TOKEN. Run from the repo root.
set -euo pipefail

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
if [ -z "$version" ]; then
  echo "::error::no workspace version in Cargo.toml" >&2
  exit 1
fi

mode=
mac=true
if [ "${EVENT:?EVENT is not set}" = workflow_dispatch ]; then
  mode=dry-run
elif [ "$EVENT" = pull_request ]; then
  # Every target, before the merge publishes: a release PR, or a change to how releases are
  # built. Any other PR touching Cargo.toml has nothing to check here.
  if [[ ${HEAD_REF:-} == release/* ]]; then
    mode=dry-run
  else
    changed="$(git diff --name-only HEAD^1 HEAD)"
    # The tests of these scripts change no file of a release (ci.yml runs them).
    ours="$(grep -E '^(\.github/workflows/release\.yml|scripts/release/)' <<<"$changed" | grep -vE '^scripts/release/test-[^/]*$' || true)"
    if [ -n "$ours" ] && grep -qvE '^scripts/release/(pgo\.sh|profile-dropped\.py)$' <<<"$ours"; then
      mode=dry-run
      mac=false
      echo "not a release PR: no Mac builds; gh workflow run release.yml --ref <branch> has them" >&2
    elif [ -n "$ours" ]; then
      echo "only the profile of Linux x86_64's emu changed: its job alone" >&2
      mac=false
      mode=profile
    else
      echo "not a release PR and the release build is unchanged: no dry run" >&2
      mode=skip
    fi
  fi
elif [ "${REF_TYPE:-}" = tag ]; then
  if [ "${REF_NAME:-}" != "v$version" ]; then
    echo "::error::tag ${REF_NAME:-} does not match workspace version $version" >&2
    exit 1
  fi
  mode=release
else
  # Its own statement, so a failure stops the script (`set -e`) instead of reading as "no tag".
  # matching-refs answers an empty list, not a 404, for a tag that doesn't exist.
  if ! refs="$(gh api "repos/${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}/git/matching-refs/tags/v$version" \
    --jq '[.[].ref]')"; then
    echo "::error::could not ask GitHub whether v$version is tagged: not releasing" >&2
    exit 1
  fi
  case "$refs" in
    '[]') mode=release ;;
    *'"refs/tags/v'"$version"'"'*)
      echo "v$version is already tagged: no release" >&2
      mode=skip
      ;;
    '['*) mode=release ;; # only a longer tag (v1.2.30 for v1.2.3) matched the prefix
    *)
      echo "::error::unexpected answer asking whether v$version is tagged: $refs" >&2
      exit 1
      ;;
  esac
fi

# Windows has Android devices only (docs/development.md "Windows"); Scoop installs its zip.
build='{"target":"x86_64-unknown-linux-gnu","os":"ubuntu-22.04"},{"target":"aarch64-unknown-linux-gnu","os":"ubuntu-22.04-arm"},{"target":"x86_64-pc-windows-msvc","os":"windows-latest"}'
install=$build
if [ "$mac" = true ]; then
  # Intel is compiled on Apple silicon and started on an Intel Mac (`launch`, `desktop-launch`).
  build='{"target":"aarch64-apple-darwin","os":"macos-26"},{"target":"x86_64-apple-darwin","os":"macos-26"},'$build
  install='{"target":"aarch64-apple-darwin","os":"macos-latest"},'$install
fi

echo "version=$version"
echo "mode=$mode"
echo "mac=$mac"
echo "build=[$build]"
echo "install=[$install]"
