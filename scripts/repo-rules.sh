#!/usr/bin/env bash
# Checks repo-rules.toml (AGENTS.md's rules a machine can read: where `unsafe` may live, versions that
# must agree) with the pinned repo-rules binary, which compiles nothing: about a second.
#
#   scripts/repo-rules.sh [repo-rules check args]    e.g. --rule unsafe
#
# The binary is downloaded once into target/tools/ (or $REPO_RULES_DIR), from its GitHub release, and
# its archive's SHA-256 is checked against the one below. REPO_RULES_ROOT checks another tree.
# There is no Windows build: `cargo xtask check` skips this step there and says so; CI's `checks` job
# runs it on every pull request.
#
# To bump: set VERSION, and the three checksums from the release's `.sha256` files.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=0.5.0
case "$(uname -s) $(uname -m)" in
  "Linux x86_64")
    target=x86_64-unknown-linux-musl
    want=d746f4efc29bce549eb6d6c7442afa9a8bf78fde858951672683757863c370ec
    ;;
  "Linux aarch64" | "Linux arm64")
    target=aarch64-unknown-linux-musl
    want=112fec11a107dc18091651959c75e69c5b7ab30f5a92691d2b36bfb2611bc6b2
    ;;
  "Darwin arm64")
    target=aarch64-apple-darwin
    want=86043fc4beeaede19bd80e492839e4008f7da9e26036fe3880a50b3914f9560c
    ;;
  *)
    echo "repo-rules: no prebuilt binary for $(uname -sm); the rules were not checked" >&2
    exit 2
    ;;
esac

sum() { if command -v sha256sum >/dev/null; then sha256sum "$1"; else shasum -a 256 "$1"; fi; }

# The checksum is in the file name, so a bump never reuses an older binary.
dir=${REPO_RULES_DIR:-target/tools}
bin="$dir/repo-rules-$want"
if [[ ! -x $bin ]]; then
  archive="repo-rules-$target-v$VERSION.tar.gz"
  mkdir -p "$dir"
  tmp=$(mktemp -d "$dir/repo-rules.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  if ! curl --proto '=https' --tlsv1.2 -fsSL --retry 3 --retry-max-time 60 --connect-timeout 5 --max-time 30 -o "$tmp/$archive" \
    "https://github.com/tinkworks/repo-rules/releases/download/v$VERSION/$archive"; then
    echo "::error title=repo-rules didn't run::could not download $archive, so no rule was checked: rerun" >&2
    exit 1
  fi
  got=$(sum "$tmp/$archive" | cut -d' ' -f1)
  [[ $got == "$want" ]] || {
    echo "repo-rules: $archive has SHA-256 $got, expected $want" >&2
    exit 1
  }
  tar -xzf "$tmp/$archive" -C "$tmp" repo-rules
  mv "$tmp/repo-rules" "$bin"
fi
exec "$bin" -C "${REPO_RULES_ROOT:-.}" check "$@"
