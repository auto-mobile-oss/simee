#!/usr/bin/env bash
# Downloads a build tool and keeps it only when its SHA-256 is the one expected (#5776), so two
# builds of one source use the same tool:
#
#   scripts/ci/fetch-verified.sh <url> <sha256> <file>
#
# A download that doesn't match is removed and stops the build. FETCH_RETRIES (default 5) is how
# often curl tries a failed download again; the tests set it to 0.
set -euo pipefail

if [[ $# -ne 3 ]]; then
  echo "usage: scripts/ci/fetch-verified.sh <url> <sha256> <file>" >&2
  exit 2
fi
url=$1 want=$2 file=$3

curl -sSfL --retry "${FETCH_RETRIES:-5}" --retry-all-errors --connect-timeout 30 --max-time 300 -o "$file.part" "$url" || {
  rm -f "$file.part"
  echo "::error::fetch-verified: $url didn't download" >&2
  exit 1
}
if command -v sha256sum >/dev/null 2>&1; then
  got=$(sha256sum <"$file.part")
else
  got=$(shasum -a 256 <"$file.part")
fi
got=${got%% *}
if [[ $got != "$want" ]]; then
  rm -f "$file.part"
  echo "::error::fetch-verified: $url has SHA-256 $got, not $want" >&2
  exit 1
fi
mv "$file.part" "$file"
