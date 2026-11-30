#!/usr/bin/env bash
# Check that an ffmpeg binary is an LGPL build: its `-buildconf` has no GPL or nonfree flag, it is
# built with --enable-version3, and it has the VP9 and Opus encoders (#1076). Prints the build
# configuration it checked, then `ok`; exits 1 and says why otherwise.
#
#   scripts/ffmpeg-verify-lgpl.sh path/to/ffmpeg
#
# Checked: `-buildconf` (no `--enable-gpl`, `--enable-nonfree`, and none of the libraries that need
# one: x264, x265, xvid, fdk-aac, ...), `-L` (the licence line says Lesser), `-encoders` (libvpx-vp9
# and libopus). Set FFMPEG_VERIFY_STATIC=1 on macOS to also fail on a dynamic link to anything
# outside /usr/lib and /System (a Homebrew library in the binary).
set -euo pipefail

if [[ $# -ne 1 ]]; then
  echo "usage: scripts/ffmpeg-verify-lgpl.sh <ffmpeg>" >&2
  exit 2
fi
ffmpeg=$1

fail() {
  echo "ffmpeg-verify-lgpl: $*" >&2
  exit 1
}

conf=$("$ffmpeg" -hide_banner -buildconf 2>&1) || fail "$ffmpeg -buildconf failed"
echo "$conf"

# Configure flags that make a build GPL or nonfree, as whole `--flag` words.
banned='--enable-gpl|--enable-nonfree|--enable-libx264|--enable-libx265|--enable-libxvid|--enable-libxavs2?|--enable-libdavs2|--enable-libfdk-aac|--enable-libvidstab|--enable-frei0r|--enable-librubberband|--enable-libcdio|--enable-libsmbclient|--enable-avisynth|--enable-decklink|--enable-libmpeg2'
bad=$(grep -Eow -e "$banned" <<<"$conf" | sort -u | tr '\n' ' ' || true)
[[ -z $bad ]] || fail "not an LGPL build: configure flags $bad"

grep -Eqw -e '--enable-version3' <<<"$conf" || fail "built without --enable-version3"

licence=$("$ffmpeg" -hide_banner -L 2>&1)
grep -qi 'lesser' <<<"$licence" || fail "-L does not say LGPL: $licence"

enc=$("$ffmpeg" -hide_banner -encoders 2>&1)
for e in libvpx-vp9 libopus; do
  grep -Eqw -e "$e" <<<"$enc" || fail "encoder $e is missing"
done

if [[ ${FFMPEG_VERIFY_STATIC:-} == 1 ]]; then
  # otool prints the binary's path, then one dependency per line.
  stray=$(otool -L "$ffmpeg" | tail -n +2 | awk '{print $1}' | grep -Ev '^(/usr/lib/|/System/)' || true)
  [[ -z $stray ]] || fail "links outside the system: $stray"
fi
echo "ffmpeg-verify-lgpl: ok"
