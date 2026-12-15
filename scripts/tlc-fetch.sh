#!/usr/bin/env bash
# Download the pinned tla2tools.jar (TLC, the TLA+ model checker), verify its SHA-256 and print its
# path. docs/specs uses it; use it by hand for the same checker:
#
#   export TLA2TOOLS=$(scripts/tlc-fetch.sh)             # cached under ~/.cache/simee
#   export TLA2TOOLS=$(scripts/tlc-fetch.sh "$dir")      # or in a directory of your choice
#
# Prints the path of the verified jar on stdout (everything else goes to stderr). The jar is
# checked against the pin below every run, cached or not. To bump: take the tag from
# https://github.com/tlaplus/tlaplus/releases, read the asset's digest with
# `gh api repos/tlaplus/tlaplus/releases/tags/<tag> --jq '.assets[] | select(.name=="tla2tools.jar") | .digest'`,
# and change VERSION and SHA256 here, nothing else.
# TLC_BASE_URL replaces the download location (a local mirror: `<base>/tla2tools.jar`).
set -euo pipefail

VERSION=v1.8.0
SHA256=23fd7a13617b05a86f2ed3de0d86776968fa1f4096bbff2f5db98190728d091d

base=${TLC_BASE_URL:-https://github.com/tlaplus/tlaplus/releases/download/$VERSION}
dir=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/tlc/$VERSION}
jar=tla2tools.jar
mkdir -p "$dir"

sha256_of() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

verified() {
  [[ -f $dir/$jar && $(sha256_of "$dir/$jar") == "$SHA256" ]]
}

if ! verified; then
  # Download beside the target and move it into place only once it is whole.
  rm -f "$dir/$jar" "$dir/$jar.part"
  echo "tlc-fetch: downloading $base/$jar" >&2
  curl -fsSL --retry 6 -o "$dir/$jar.part" "$base/$jar"
  mv "$dir/$jar.part" "$dir/$jar"
  if ! verified; then
    echo "tlc-fetch: $jar does not match the pinned SHA-256 $SHA256 (got $(sha256_of "$dir/$jar"))" >&2
    rm -f "$dir/$jar"
    exit 1
  fi
fi
echo "$dir/$jar"
