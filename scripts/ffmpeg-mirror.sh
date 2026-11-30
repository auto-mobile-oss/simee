#!/usr/bin/env bash
# Copy FFmpeg-Builds' pinned `lgpl` Linux assets into a directory, each checked against its SHA-256
# in scripts/ffmpeg-pins.sh, with a `.sha256` file beside it (#1076). FFmpeg-Builds deletes its
# daily tags after 14 days, so CI re-publishes the verified assets as simee release assets.
#
#   scripts/ffmpeg-mirror.sh out/              # both Linux assets
#   scripts/ffmpeg-mirror.sh out/ amd64        # one: amd64 or arm64
#
# FFMPEG_BUILDS_BASE_URL replaces the download location (tests). Each tarball must carry the
# licence texts (LICENSE.txt); a missing one fails the run.
set -euo pipefail
cd "$(dirname "$0")/.."
# shellcheck source=scripts/ffmpeg-pins.sh
. scripts/ffmpeg-pins.sh

if [[ $# -lt 1 || $# -gt 2 ]]; then
  echo "usage: scripts/ffmpeg-mirror.sh <dir> [amd64|arm64]" >&2
  exit 2
fi
out=$1
want=${2:-all}
base=${FFMPEG_BUILDS_BASE_URL:-$FFB_BASE}
mkdir -p "$out"

sha256_of() {
  if command -v sha256sum >/dev/null; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

mirror() {
  local asset=$1 sha=$2
  echo "ffmpeg-mirror: downloading $base/$asset" >&2
  rm -f "$out/$asset" "$out/$asset.part"
  curl -fsSL --retry 3 -o "$out/$asset.part" "$base/$asset"
  local got
  got=$(sha256_of "$out/$asset.part")
  if [[ $got != "$sha" ]]; then
    echo "ffmpeg-mirror: $asset does not match the pinned SHA-256 $sha (got $got)" >&2
    rm -f "$out/$asset.part"
    exit 1
  fi
  local members
  members=$(tar -tJf "$out/$asset.part")
  if ! grep -q 'LICENSE\.txt$' <<<"$members"; then
    echo "ffmpeg-mirror: $asset carries no LICENSE.txt" >&2
    rm -f "$out/$asset.part"
    exit 1
  fi
  mv "$out/$asset.part" "$out/$asset"
  (cd "$out" && printf '%s  %s\n' "$sha" "$asset" >"$asset.sha256")
}

[[ $want == all || $want == amd64 || $want == arm64 ]] || {
  echo "ffmpeg-mirror: unknown asset set '$want'" >&2
  exit 2
}
if [[ $want == all || $want == amd64 ]]; then mirror "$FFB_LINUX_AMD64_ASSET" "$FFB_LINUX_AMD64_SHA256"; fi
if [[ $want == all || $want == arm64 ]]; then mirror "$FFB_LINUX_ARM64_ASSET" "$FFB_LINUX_ARM64_SHA256"; fi
