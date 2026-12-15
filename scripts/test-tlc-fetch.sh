#!/usr/bin/env bash
# tlc-fetch.sh refuses a jar that doesn't match the pin, and leaves nothing cached.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1
tmp=$(mktemp -d "${TMPDIR:-/tmp}/tlc-fetch-test-XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/mirror" "$tmp/cache"
echo "not a jar" >"$tmp/mirror/tla2tools.jar"
if TLC_BASE_URL=file://$tmp/mirror scripts/tlc-fetch.sh "$tmp/cache" >"$tmp/out" 2>"$tmp/err"; then
  echo "FAIL: a jar with the wrong checksum was accepted" >&2
  exit 1
fi
grep -q "does not match the pinned SHA-256" "$tmp/err" || {
  echo "FAIL: no checksum message" >&2
  cat "$tmp/err" >&2
  exit 1
}
[[ -e $tmp/cache/tla2tools.jar ]] && {
  echo "FAIL: the bad jar was left in the cache" >&2
  exit 1
}
echo "ok"
