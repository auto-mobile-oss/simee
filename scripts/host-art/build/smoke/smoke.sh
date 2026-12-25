#!/usr/bin/env bash
# Compiles smoke/Hello.java and smoke/Hot.java to dex and runs them on the host ART build.sh made:
# the check that the runtime, its boot jar, libcore's natives and ICU work together, and that
# compiled code gives the interpreter's answers.
#
#   scripts/host-art/build/smoke/smoke.sh <work dir> [runtime]   # the dir given to build.sh
#
# The runtime is <work dir>/out, or the one named: a directory package.sh's archive unpacks to.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dir=$(cd "${1:?usage: smoke.sh <work dir> [runtime]}" && pwd)
art=$(cd "${2:-$dir/out}" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
javac --release 17 -nowarn -d "$tmp" "$here/Hello.java" "$here/Hot.java"
java -cp "$dir/r8-9.6.3.jar" com.android.tools.r8.D8 --min-api 36 --output "$tmp" "$tmp"/*.class
got=$("$here/../run.sh" "$art" -cp "$tmp/classes.dex" Hello 2>"$tmp/err") || {
  cat "$tmp/err" >&2
  exit 1
}
echo "$got"
# The French line groups with U+202F, so the pattern skips over the separators.
for want in '^hello from simee-built host ART .* 100 ' '^1.*234.*567,89$' '^deflate round trip ok$' '^wait ok$' \
  '^time zones ok$' '^large arrays ok$' '^cpu time ok$' '^security ok$' '^files and sockets ok$' '^faults ok$' '^method handles ok$' '^xml ok$'; do
  grep -q "$want" <<<"$got" || {
    echo "smoke.sh: no line matches '$want'" >&2
    exit 1
  }
done

# The interpreter and the JIT print the same number, and the JIT did compile.
hot() { "$here/../run.sh" "$art" "$@" -cp "$tmp/classes.dex" Hot; }
if ! hot -Xint >"$tmp/int" 2>"$tmp/err" || ! hot -Xjitthreshold:100 -verbose:jit >"$tmp/jit" 2>"$tmp/err"; then
  tail -50 "$tmp/err" >&2
  exit 1
fi
if ! grep -q '^hot ' "$tmp/int" || [[ $(grep '^hot ' "$tmp/int") != "$(grep '^hot ' "$tmp/jit")" ]]; then
  echo "smoke.sh: the interpreter says '$(cat "$tmp/int")', compiled code '$(cat "$tmp/jit")'" >&2
  exit 1
fi
grep -q 'Compiling method long Hot.round' "$tmp/err" "$tmp/jit" || {
  echo "smoke.sh: the JIT compiled nothing" >&2
  exit 1
}
echo "compiled code ok"

# On macOS, a run started with SIGQUIT ignored (as a script's background jobs are) dumps its stacks
# when told to, native frames too, and still ends (patches/art.darwin-diagnostics.patch).
if [[ $(uname -s) == Darwin ]]; then
  (
    trap '' QUIT
    exec "$here/../run.sh" "$art" -cp "$tmp/classes.dex" Hello dump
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
