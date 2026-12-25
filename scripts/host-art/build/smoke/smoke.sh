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
for want in '^hello from simee-built host ART .* 100 ' '^1.*234.*567,89$' '^deflate round trip ok$' '^wait ok$' \
  '^time zones ok$' '^large arrays ok$' '^cpu time ok$' '^security ok$' '^files and sockets ok$' '^faults ok$' '^method handles ok$'; do
  grep -q "$want" <<<"$got" || {
    echo "smoke.sh: no line matches '$want'" >&2
    exit 1
  }
done

# On macOS, a run started with SIGQUIT ignored (as a script's background jobs are) dumps its stacks
# when told to, native frames too, and still ends (patches/art.darwin-diagnostics.patch).
if [[ $(uname -s) == Darwin ]]; then
  (
    trap '' QUIT
    exec "$here/../run.sh" "$dir/out" -cp "$tmp/classes.dex" Hello dump
  ) >"$tmp/dump" 2>&1 &
  pid=$!
  for _ in $(seq 60); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.5
  done
  if kill -9 "$pid" 2>/dev/null; then
    echo "smoke.sh: a run with SIGQUIT ignored didn't end in 30 s" >&2
    exit 1
  fi
  wait "$pid" || {
    cat "$tmp/dump" >&2
    exit 1
  }
  grep -q 'native: #0.*libart.dylib (art::' "$tmp/dump" || {
    echo "smoke.sh: no native frames in the stack dump" >&2
    exit 1
  }
  echo "stack dump ok"
fi
