#!/usr/bin/env bash
# Compiles smoke/Hello.java to dex and runs it on the host ART build.sh made: the check that the
# runtime, its boot jar, libcore's natives and ICU work together.
#
#   scripts/host-art/build/smoke/smoke.sh <work dir>   # the dir given to build.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dir=$(cd "${1:?usage: smoke.sh <work dir>}" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
javac --release 17 -nowarn -d "$tmp" "$here/Hello.java"
java -cp "$dir/r8-9.6.3.jar" com.android.tools.r8.D8 --min-api 36 --output "$tmp" "$tmp"/*.class
got=$("$here/../run.sh" "$dir/out" -cp "$tmp/classes.dex" Hello 2>"$tmp/err") || {
  cat "$tmp/err" >&2
  exit 1
}
echo "$got"
# The French line groups with U+202F, so the pattern skips over the separators.
if ! grep -q '^hello from simee-built host ART .* 100 ' <<<"$got" || ! grep -q '^1.*234.*567,89$' <<<"$got" ||
  ! grep -q '^deflate round trip ok$' <<<"$got" || ! grep -q '^wait ok$' <<<"$got" ||
  ! grep -q '^time zones ok$' <<<"$got" ||
  ! grep -q '^large arrays ok$' <<<"$got"; then
  echo "smoke.sh: unexpected output" >&2
  exit 1
fi
