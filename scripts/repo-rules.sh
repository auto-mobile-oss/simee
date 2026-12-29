#!/usr/bin/env bash
# Checks repo-rules.toml (AGENTS.md's rules a machine can read: where `unsafe` may live, versions that
# must agree) with the pinned repo-rules binary, which compiles nothing: about a second.
#
#   scripts/repo-rules.sh [repo-rules check args]    e.g. --rule unsafe
#
# The binary is downloaded once into target/tools/ (or $REPO_RULES_DIR), from its GitHub release, and
# its archive's SHA-256 is checked against the one below. A `repo-rules` on PATH at VERSION is used instead (mek's
# machine image has one, checked against the same SHA-256 when the image was built; its jobs have no network).
# REPO_RULES_ROOT checks another tree.
# There is no Windows build: `cargo xtask check` skips this step there and says so; CI's `checks` job
# runs it on every pull request.
#
# To bump: set VERSION, and the three checksums from the release's `.sha256` files.
set -euo pipefail
cd "$(dirname "$0")/.."

VERSION=0.5.1
case "$(uname -s) $(uname -m)" in
  "Linux x86_64")
    target=x86_64-unknown-linux-musl
    want=eaaaac62b469f3a46f3ceaaac3c157759e1b890a04fffde8d20faee6f6a9714f
    ;;
  "Linux aarch64" | "Linux arm64")
    target=aarch64-unknown-linux-musl
    want=55395a065a59995d03c0ea567f6e77796bdbace8f2ae8a2860bd7a660bdff223
    ;;
  "Darwin arm64")
    target=aarch64-apple-darwin
    want=58cbff1e9f3a01da8d3511c49c5f882206f1a9ec32a0c623ce4f3c954caca6b3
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
if [[ ! -x $bin ]] && command -v repo-rules >/dev/null && [[ $(repo-rules --version 2>/dev/null) == "repo-rules $VERSION" ]]; then
  bin=$(command -v repo-rules)
fi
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
