#!/usr/bin/env bash
# Download the pinned tlala (the TLA+ model checker, https://github.com/tinkworks/tlala), verify its
# archive's SHA-256 and print the binary's path. docs/specs uses it; use it by hand for the same checker:
#
#   "$(scripts/tlala-fetch.sh)" check Spec.tla           # cached under ~/.cache/simee
#   "$(scripts/tlala-fetch.sh "$dir")" check Spec.tla    # or in a directory of your choice
#
# Prints the path of the binary on stdout (everything else goes to stderr). The archive is checked
# against the pin below every run, cached or not, and unpacked again. To bump: change VERSION and the
# checksums, which are in the release's `.sha256` files.
# TLALA_BASE_URL replaces the download location (a local mirror: `<base>/<archive>`).
set -euo pipefail

VERSION=0.1.1
case "$(uname -s) $(uname -m)" in
  "Linux x86_64")
    target=x86_64-unknown-linux-musl
    SHA256=1c558398d67d6f5449d243791eaa1e54f825f91fd7cc4193dcfff633f932e9cf
    ;;
  "Linux aarch64")
    target=aarch64-unknown-linux-musl
    SHA256=ab4587552cb943a9f4777c7e827c26f6d3918d0ccec7737d3589eb8da86ec814
    ;;
  "Darwin arm64")
    target=aarch64-apple-darwin
    SHA256=5608f0f5b863933c38c405bcc9d0a150c221941cb346a505b347b82a42226b8a
    ;;
  *)
    echo "tlala-fetch: no tlala binary for $(uname -s) $(uname -m); build it and set TLALA" >&2
    exit 1
    ;;
esac

base=${TLALA_BASE_URL:-https://github.com/tinkworks/tlala/releases/download/v$VERSION}
dir=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/tlala/$VERSION}
archive=tlala-$target-v$VERSION.tar.gz
mkdir -p "$dir"

sha256_of() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

verified() {
  [[ -f $dir/$archive && $(sha256_of "$dir/$archive") == "$SHA256" ]]
}

if ! verified; then
  # Download beside the target and move it into place only once it is whole.
  rm -f "$dir/$archive" "$dir/$archive.part"
  echo "tlala-fetch: downloading $base/$archive" >&2
  curl -fsSL --retry 6 -o "$dir/$archive.part" "$base/$archive"
  mv "$dir/$archive.part" "$dir/$archive"
  if ! verified; then
    echo "tlala-fetch: $archive does not match the pinned SHA-256 $SHA256 (got $(sha256_of "$dir/$archive"))" >&2
    rm -f "$dir/$archive"
    exit 1
  fi
fi
# Unpacked beside the cached binary and moved over it, so a run that is using it keeps its file.
unpacked=$(mktemp -d "$dir/unpack-XXXXXX")
trap 'rm -rf "$unpacked"' EXIT
tar -xzf "$dir/$archive" -C "$unpacked" tlala
mv -f "$unpacked/tlala" "$dir/tlala"
echo "$dir/tlala"
