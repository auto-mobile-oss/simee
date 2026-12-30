#!/usr/bin/env bash
# Download a pinned static ffmpeg for x86_64 Linux, verify its SHA-256 and unpack it (#2631). CI's
# Linux jobs use it for `simee-api`'s WebM tests (SIMEE_REQUIRE_FFMPEG) instead of
# `apt-get install ffmpeg`, whose 88 packages took 40-48 s a job to unpack and configure; this is
# one 62 MB download from GitHub's release storage and an unpack.
#
#   bin=$(scripts/ci/ffmpeg-fetch.sh "$RUNNER_TEMP/ffmpeg")   # prints the ffmpeg binary's path
#
# Everything but the path goes to stderr. The build is FFmpeg-Builds' (formerly BtbN's) GPL one: libvpx and
# libopus for the transcode, and libx264, which the record tests encode with (CI only; nothing
# simee ships links or bundles it). Pin the last build of a month: those are
# kept for two years, the other daily builds only until 14 newer ones exist (their README's "Release
# Retention Policy"). Once a pin is deleted the fetch fails and the jobs fall back to apt with a
# warning. The archive is checked against the pin every run. To bump: pick a month's last release at
# https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases, set TAG, ASSET and SHA256 from its
# `linux64-gpl-<major>.<minor>` asset (the API's `digest` field), nothing else.
# FFMPEG_BASE_URL replaces the download location. A failure exits non-zero: the caller falls back
# to apt.
set -euo pipefail

TAG=autobuild-2026-11-30-12-45
ASSET=ffmpeg-n8.1.3-1018-g945159fc5b-linux64-gpl-8.1
SHA256=3bd3f0fbc19de29dc1ab395ca8539cd4f202d6a95be6a7ff7a8e2ddb966f92da

if [[ "$(uname -s)-$(uname -m)" != Linux-x86_64 ]]; then
  echo "ffmpeg-fetch: the pin is for x86_64 Linux only, not $(uname -s)-$(uname -m)" >&2
  exit 1
fi

base=${FFMPEG_BASE_URL:-https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/$TAG}
dir=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/ffmpeg/$ASSET}
archive="$ASSET.tar.xz"
mkdir -p "$dir"

verified() {
  [[ -f $dir/$archive && $(sha256sum "$dir/$archive" | cut -d' ' -f1) == "$SHA256" ]]
}

if ! verified; then
  rm -f "$dir/$archive" "$dir/$archive.part"
  echo "ffmpeg-fetch: downloading $base/$archive" >&2
  curl -fsSL --retry 6 --max-time 120 -o "$dir/$archive.part" "$base/$archive"
  mv "$dir/$archive.part" "$dir/$archive"
  if ! verified; then
    echo "ffmpeg-fetch: $archive does not match the pinned SHA-256 $SHA256 (got $(sha256sum "$dir/$archive" | cut -d' ' -f1))" >&2
    rm -f "$dir/$archive"
    exit 1
  fi
fi

rm -rf "${dir:?}/$ASSET"
tar -xJf "$dir/$archive" -C "$dir" "$ASSET/bin/ffmpeg" "$ASSET/bin/ffprobe"
bin=$dir/$ASSET/bin/ffmpeg
# The encoders the transcode needs (sim-core's `ffmpeg` module), so a build that lacks one fails
# here, by name, rather than as a test failure later.
encoders=$("$bin" -hide_banner -encoders 2>/dev/null)
for e in libvpx-vp9 libopus libx264; do
  if ! grep -q " $e " <<<"$encoders"; then
    echo "ffmpeg-fetch: $ASSET has no $e encoder" >&2
    exit 1
  fi
done
"$bin" -hide_banner -version | head -1 >&2
echo "$bin"
