#!/usr/bin/env bash
# Build simee's LGPL ffmpeg from source on macOS (#1076): ffmpeg, with libvpx (VP9) and libopus
# linked statically, `--enable-version3`, never `--enable-gpl` or `--enable-nonfree`. Every source
# is checked against its pin in scripts/ffmpeg-pins.sh; ffmpeg's also against its release
# signature. CI's `ffmpeg` workflow runs it on a hosted macOS runner per architecture.
#
#   scripts/ffmpeg-build.sh <out-dir> [work-dir]
#
# Needs curl, gpg, xz, make, pkg-config and (x86_64 only) nasm (`brew install pkgconf nasm`).
# Writes `<out-dir>/ffmpeg-<version>-macos-<arch>.tar.xz` (ffmpeg, ffprobe, the licence texts, the
# build configuration and where the sources are) and its `.sha256`. The build runs
# scripts/ffmpeg-verify-lgpl.sh on the result and fails if it is not LGPL.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
# shellcheck source=scripts/ffmpeg-pins.sh
. scripts/ffmpeg-pins.sh

if [[ $# -lt 1 || $# -gt 2 ]]; then
  echo "usage: scripts/ffmpeg-build.sh <out-dir> [work-dir]" >&2
  exit 2
fi
[[ $(uname -s) == Darwin ]] || {
  echo "ffmpeg-build: macOS only (Linux assets come from scripts/ffmpeg-mirror.sh)" >&2
  exit 1
}
mkdir -p "$1"
out=$(cd "$1" && pwd)
mkdir -p "${2:-$out/work}"
work=$(cd "${2:-$out/work}" && pwd)

case $(uname -m) in
  arm64) arch=arm64 ;;
  x86_64) arch=x86_64 ;;
  *)
    echo "ffmpeg-build: unsupported machine $(uname -m)" >&2
    exit 1
    ;;
esac
name=ffmpeg-$FFMPEG_VERSION-macos-$arch
jobs=$(sysctl -n hw.ncpu)

sha256_of() { shasum -a 256 "$1" | cut -d' ' -f1; }

# fetch <url> <sha256> <file>: download beside the target, keep it only if it matches the pin.
fetch() {
  local url=$1 sha=$2 file=$3
  if [[ -f $file && $(sha256_of "$file") == "$sha" ]]; then return; fi
  rm -f "$file" "$file.part"
  echo "ffmpeg-build: downloading $url" >&2
  curl -fsSL --retry 3 -o "$file.part" "$url"
  mv "$file.part" "$file"
  if [[ $(sha256_of "$file") != "$sha" ]]; then
    echo "ffmpeg-build: $(basename "$file") does not match the pinned SHA-256 $sha (got $(sha256_of "$file"))" >&2
    rm -f "$file"
    exit 1
  fi
}

src=$work/src
prefix=$work/prefix
rm -rf "$src" "$prefix" "$work/gnupg"
mkdir -p "$src" "$prefix" "$work/dl"
chmod 700 "$work" 2>/dev/null || true

fetch "$FFMPEG_URL" "$FFMPEG_SHA256" "$work/dl/ffmpeg.tar.xz"
fetch "$LIBVPX_URL" "$LIBVPX_SHA256" "$work/dl/libvpx.tar.gz"
fetch "$OPUS_URL" "$OPUS_SHA256" "$work/dl/opus.tar.gz"

# ffmpeg's detached signature must come from the pinned release key.
mkdir -m 700 "$work/gnupg"
curl -fsSL --retry 3 -o "$work/dl/ffmpeg.tar.xz.asc" "$FFMPEG_URL.asc"
curl -fsSL --retry 3 -o "$work/dl/ffmpeg-key.asc" "$FFMPEG_KEY_URL"
export GNUPGHOME=$work/gnupg
gpg --batch --quiet --import "$work/dl/ffmpeg-key.asc"
status=$(gpg --batch --status-fd 1 --verify "$work/dl/ffmpeg.tar.xz.asc" "$work/dl/ffmpeg.tar.xz" 2>/dev/null || true)
if ! grep -q "^\[GNUPG:\] VALIDSIG .* $FFMPEG_KEY_FINGERPRINT\$" <<<"$status"; then
  echo "ffmpeg-build: ffmpeg-$FFMPEG_VERSION.tar.xz has no valid signature from $FFMPEG_KEY_FINGERPRINT" >&2
  exit 1
fi

tar -xzf "$work/dl/libvpx.tar.gz" -C "$src"
tar -xzf "$work/dl/opus.tar.gz" -C "$src"
tar -xJf "$work/dl/ffmpeg.tar.xz" -C "$src"

# Only these libraries are seen by the build, never Homebrew's.
export MACOSX_DEPLOYMENT_TARGET=$MACOS_DEPLOYMENT_TARGET
export PKG_CONFIG_LIBDIR=$prefix/lib/pkgconfig
export PKG_CONFIG_PATH=$prefix/lib/pkgconfig

echo "ffmpeg-build: libvpx $LIBVPX_VERSION" >&2
(
  cd "$src/libvpx-$LIBVPX_VERSION"
  ./configure --prefix="$prefix" --disable-shared --enable-static --enable-pic \
    --enable-vp8 --enable-vp9 --disable-examples --disable-tools --disable-docs --disable-unit-tests
  make -j"$jobs"
  make install
)

echo "ffmpeg-build: opus $OPUS_VERSION" >&2
(
  cd "$src/opus-$OPUS_VERSION"
  ./configure --prefix="$prefix" --disable-shared --enable-static --disable-doc --disable-extra-programs
  make -j"$jobs"
  make install
)

echo "ffmpeg-build: ffmpeg $FFMPEG_VERSION" >&2
(
  cd "$src/ffmpeg-$FFMPEG_VERSION"
  # --disable-autodetect keeps anything installed on the host out; the system frameworks and
  # zlib are named. Not --enable-gpl, not --enable-nonfree.
  ./configure --prefix="$prefix" --enable-version3 \
    --enable-libvpx --enable-libopus --enable-zlib --enable-videotoolbox --enable-audiotoolbox \
    --disable-autodetect --disable-ffplay --disable-doc --disable-debug --disable-shared \
    --enable-static --pkg-config-flags=--static \
    --extra-cflags="-I$prefix/include -mmacosx-version-min=$MACOS_DEPLOYMENT_TARGET" \
    --extra-ldflags="-L$prefix/lib -mmacosx-version-min=$MACOS_DEPLOYMENT_TARGET"
  make -j"$jobs"
  make install
)

bin=$prefix/bin
strip -x "$bin/ffmpeg" "$bin/ffprobe"
FFMPEG_VERIFY_STATIC=1 "$root/scripts/ffmpeg-verify-lgpl.sh" "$bin/ffmpeg" >"$work/buildconf.txt"

# Stage the package: binaries, licences, and what a recipient needs to rebuild it.
pkg=$work/$name
rm -rf "$pkg"
mkdir -p "$pkg/licenses"
cp "$bin/ffmpeg" "$bin/ffprobe" "$pkg/"
cp "$src/ffmpeg-$FFMPEG_VERSION/COPYING.LGPLv3" "$src/ffmpeg-$FFMPEG_VERSION/COPYING.LGPLv2.1" "$pkg/licenses/"
cp "$src/libvpx-$LIBVPX_VERSION/LICENSE" "$pkg/licenses/libvpx-LICENSE"
cp "$src/libvpx-$LIBVPX_VERSION/PATENTS" "$pkg/licenses/libvpx-PATENTS"
cp "$src/opus-$OPUS_VERSION/COPYING" "$pkg/licenses/opus-COPYING"
cat >"$pkg/BUILD.txt" <<TXT
ffmpeg $FFMPEG_VERSION for macOS $arch, built by simee's CI (scripts/ffmpeg-build.sh) under the LGPL
version 3: libvpx $LIBVPX_VERSION and libopus $OPUS_VERSION linked statically, no GPL or nonfree part.

Sources (SHA-256 pinned in scripts/ffmpeg-pins.sh):
  $FFMPEG_URL  $FFMPEG_SHA256
  $LIBVPX_URL  $LIBVPX_SHA256
  $OPUS_URL  $OPUS_SHA256

$(cat "$work/buildconf.txt")
TXT

tar -C "$work" -cJf "$out/$name.tar.xz" "$name"
(cd "$out" && printf '%s  %s\n' "$(sha256_of "$name.tar.xz")" "$name.tar.xz" >"$name.tar.xz.sha256")
echo "ffmpeg-build: wrote $out/$name.tar.xz" >&2
