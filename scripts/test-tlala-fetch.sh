#!/usr/bin/env bash
# tlala-fetch.sh refuses an archive that doesn't match the pin, and leaves nothing cached.
set -uo pipefail
cd "$(dirname "$0")/.." || exit 1
tmp=$(mktemp -d "${TMPDIR:-/tmp}/simee-tlala-fetch-test-XXXXXX")
trap 'rm -rf "$tmp"' EXIT
mkdir "$tmp/mirror" "$tmp/cache"
version=$(sed -n 's/^VERSION=//p' scripts/tlala-fetch.sh)
for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin; do
  echo "not an archive" >"$tmp/mirror/tlala-$target-v$version.tar.gz"
done
if TLALA_BASE_URL=file://$tmp/mirror scripts/tlala-fetch.sh "$tmp/cache" >"$tmp/out" 2>"$tmp/err"; then
  echo "FAIL: an archive with the wrong checksum was accepted" >&2
  exit 1
fi
grep -q "does not match the pinned SHA-256" "$tmp/err" || {
  echo "FAIL: no checksum message" >&2
  cat "$tmp/err" >&2
  exit 1
}
[[ -s $tmp/out ]] && {
  echo "FAIL: a path was printed" >&2
  exit 1
}
[[ -n $(ls -A "$tmp/cache") ]] && {
  echo "FAIL: something was left in the cache" >&2
  exit 1
}
echo "ok"
