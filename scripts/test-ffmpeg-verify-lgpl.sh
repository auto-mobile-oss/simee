#!/usr/bin/env bash
# Tests scripts/ffmpeg-verify-lgpl.sh and scripts/ffmpeg-mirror.sh against fake ffmpegs and a local
# file server's stand-in (no network, no real ffmpeg): `bash scripts/test-ffmpeg-verify-lgpl.sh`.
set -euo pipefail
cd "$(dirname "$0")/.."
verify=$PWD/scripts/ffmpeg-verify-lgpl.sh
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
failures=0

# fake <name> <buildconf> <licence line> <encoders>: an `ffmpeg` that answers the three queries.
fake() {
  local f=$tmp/$1
  cat >"$f" <<SH
#!/usr/bin/env bash
case "\$*" in
  *-buildconf*) printf '%s\n' "$2" ;;
  *-L*) printf '%s\n' "$3" ;;
  *-encoders*) printf '%s\n' "$4" ;;
esac
SH
  chmod +x "$f"
  echo "$f"
}

lgpl_conf='configuration: --enable-version3 --enable-libvpx --enable-libopus --disable-shared'
lgpl_lic='ffmpeg is free software; you can redistribute it under the GNU Lesser General Public License version 3 or later'
both_enc=' V....D libvpx-vp9  libvpx VP9
 A....D libopus  libopus Opus'

expect() { # <label> <want: 0|1> <message fragment or ""> <binary>
  local out rc=0
  out=$("$verify" "$4" 2>&1) || rc=$?
  if [[ $rc -ne $2 ]] || { [[ -n $3 ]] && ! grep -q -- "$3" <<<"$out"; }; then
    echo "FAIL: $1 (exit $rc, want $2, wanted '$3')" >&2
    echo "$out" >&2
    failures=$((failures + 1))
  else
    echo "ok: $1"
  fi
}

expect "an LGPL build passes" 0 "ffmpeg-verify-lgpl: ok" "$(fake good "$lgpl_conf" "$lgpl_lic" "$both_enc")"
expect "--enable-gpl fails" 1 "--enable-gpl" "$(fake gpl "$lgpl_conf --enable-gpl" "$lgpl_lic" "$both_enc")"
expect "--enable-nonfree fails" 1 "--enable-nonfree" "$(fake nonfree "$lgpl_conf --enable-nonfree" "$lgpl_lic" "$both_enc")"
expect "x264 fails" 1 "--enable-libx264" "$(fake x264 "$lgpl_conf --enable-libx264" "$lgpl_lic" "$both_enc")"
# A flag that merely contains the word is not the flag: --disable-gpl is what an LGPL build may say.
expect "--disable-gpl passes" 0 "ok" "$(fake disable "$lgpl_conf --disable-gpl" "$lgpl_lic" "$both_enc")"
expect "no --enable-version3 fails" 1 "version3" "$(fake v2 'configuration: --enable-libvpx --enable-libopus' "$lgpl_lic" "$both_enc")"
expect "a GPL licence line fails" 1 "does not say LGPL" "$(fake lic "$lgpl_conf" 'GNU General Public License version 2' "$both_enc")"
expect "no VP9 encoder fails" 1 "libvpx-vp9" "$(fake novp9 "$lgpl_conf" "$lgpl_lic" ' A....D libopus  libopus Opus')"
expect "no Opus encoder fails" 1 "libopus" "$(fake noopus "$lgpl_conf" "$lgpl_lic" ' V....D libvpx-vp9  libvpx VP9')"

# The mirror refuses an asset that does not match its pin.
mkdir "$tmp/ffb"
echo not-a-tarball >"$tmp/ffb/$(. scripts/ffmpeg-pins.sh && echo "$FFB_LINUX_AMD64_ASSET")"
rc=0
out=$(FFMPEG_BUILDS_BASE_URL="file://$tmp/ffb" scripts/ffmpeg-mirror.sh "$tmp/mirror" amd64 2>&1) || rc=$?
if [[ $rc -eq 1 ]] && grep -q 'does not match the pinned SHA-256' <<<"$out" && [[ -z $(ls "$tmp/mirror") ]]; then
  echo "ok: the mirror rejects an unpinned asset and keeps nothing"
else
  echo "FAIL: the mirror accepted a bad asset (exit $rc)" >&2
  echo "$out" >&2
  failures=$((failures + 1))
fi

[[ $failures -eq 0 ]] || exit 1
