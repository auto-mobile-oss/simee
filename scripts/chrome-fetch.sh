#!/usr/bin/env bash
# Download the pinned Chrome for Testing build for this host, verify its SHA-256 and unpack it. CI
# uses it for the Chromium WHEP playback tests (crates/sim-whep-tests); use it by hand for the same
# browser:
#
#   export CHROME_BIN=$(scripts/chrome-fetch.sh)             # cached under ~/.cache/simee
#   export CHROME_BIN=$(scripts/chrome-fetch.sh "$dir")      # or in a directory of your choice
#   CHROME_BIN=... MEDIAMTX_BIN=... cargo test -p simee-whep-tests --features openh264
#
# Prints the path of the verified Chrome binary on stdout (everything else goes to stderr).
# Chrome for Testing is Google's build for automation: versioned, never auto-updated, with H.264
# in WebRTC. The archive is checked against the pin below every run, cached or not, and the binary
# is always unpacked from the verified archive. To bump: take the version and each platform's
# archive from https://googlechromelabs.github.io/chrome-for-testing/known-good-versions-with-downloads.json,
# download the four archives, `sha256sum` them (Google publishes no checksums), and change VERSION
# and the hashes here, nothing else.
# CHROME_BASE_URL replaces the download location (a local mirror: `<base>/<platform>/chrome-<platform>.zip`).
set -euo pipefail

VERSION=158.0.8127.88
SHA256_LINUX64=59e3b43f8b3aaa292238fbdcfb36a93127debd53e212510dcdc2cc8812b4b57e
SHA256_LINUX_ARM64=91669b5de79af808d498037dd974e4b09461776a1b5240b3bb656abd17e5d3ab
SHA256_MAC_X64=4529a2bdbea10cf69f79b8b0ff43a5a23e8dc8b033da85cbe873afb81855579a
SHA256_MAC_ARM64=6caf16b007aafaf6d4a4db252262be8ebbf0d91a2af005257e388996dbe463d6

base=${CHROME_BASE_URL:-https://storage.googleapis.com/chrome-for-testing-public/$VERSION}

# platform: the directory in the download location; folder: the archive's top directory; bin: the
# executable inside it.
case "$(uname -s)-$(uname -m)" in
  Linux-x86_64)
    platform=linux64 sha=$SHA256_LINUX64 bin=chrome
    ;;
  Linux-aarch64 | Linux-arm64)
    platform=linux-arm64 sha=$SHA256_LINUX_ARM64 bin=chrome
    ;;
  Darwin-x86_64)
    platform=mac-x64 sha=$SHA256_MAC_X64 bin="Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
    ;;
  Darwin-arm64)
    platform=mac-arm64 sha=$SHA256_MAC_ARM64 bin="Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing"
    ;;
  *)
    echo "chrome-fetch: no Chrome for Testing $VERSION pin for $(uname -s)-$(uname -m)" >&2
    exit 1
    ;;
esac

folder=chrome-$platform
archive=$folder.zip
dir=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/chrome/$VERSION-$platform}
mkdir -p "$dir"

sha256_of() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

verified() {
  [[ -f $dir/$archive && $(sha256_of "$dir/$archive") == "$sha" ]]
}

if ! verified; then
  # Download beside the target and move it into place only once it is whole.
  rm -f "$dir/$archive" "$dir/$archive.part"
  echo "chrome-fetch: downloading $base/$platform/$archive" >&2
  # Six retries back off for about a minute: a hosted runner's DNS once failed for longer than three (7 s).
  curl -fsSL --retry 6 -o "$dir/$archive.part" "$base/$platform/$archive"
  mv "$dir/$archive.part" "$dir/$archive"
  if ! verified; then
    echo "chrome-fetch: $archive does not match the pinned SHA-256 $sha (got $(sha256_of "$dir/$archive"))" >&2
    rm -f "$dir/$archive"
    exit 1
  fi
fi

rm -rf "${dir:?}/$folder"
unzip -q "$dir/$archive" -d "$dir"
if [[ ! -x $dir/$folder/$bin ]]; then
  echo "chrome-fetch: $archive has no executable $folder/$bin" >&2
  exit 1
fi
echo "$dir/$folder/$bin"
