#!/usr/bin/env bash
# Runs smoke/NterpSmoke.java on the host ART build.sh made, twice: with the switch interpreter
# (-Xint) and with nterp (-Xusejit:false: the interpreter only, so nothing is compiled), and
# compares the two outputs. Every kind of access nterp makes to a heap reference is in it (see
# the program's comment); with the heap window (HOST_ART_CFLAGS=-DART_HEAP_WINDOW=1, always on
# macOS) that is what nterp's window code is tested by.
#
#   scripts/host-art/build/smoke/nterp-smoke.sh <work dir> [extra dalvikvm flags...]
#   scripts/host-art/build/smoke/nterp-smoke.sh /tmp/hart -Xgc:gcstress     # a collection per allocation
#   scripts/host-art/build/smoke/nterp-smoke.sh /tmp/hart -Xgc:CC,preverify,postverify,presweepingverify
#
# The extra flags go to both runs. SIMEE_NTERP_SMOKE_ROUNDS=<n> repeats the nterp run n times
# (default 1). Exit status 0 when both runs print "NterpSmoke: all ok" and agree line for line.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
dir=$(cd "${1:?usage: nterp-smoke.sh <work dir> [dalvikvm flags...]}" && pwd)
shift
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
# BigFrame: methods with 500 live registers, a frame nterp refuses (kNterpMaxFrame), so they run
# in the switch interpreter and nterp calls them through the interpreter bridge.
{
  echo "public class BigFrame implements NterpSmoke.Big {"
  for m in "public long big(Object o, long x)" "public Object pick(Object a, Object b, boolean first)"; do
    echo "  $m {"
    for ((i = 0; i < 500; i++)); do echo "    int v$i = (int) (${i}L + ${i}L - ${i}L);"; done
    if [[ $m == *long* ]]; then
      echo "    int s = (int) x * 0;"
      printf '    return o.hashCode() * 0L + x * 500'
      for ((i = 0; i < 500; i++)); do printf ' + v%d * 0' "$i"; done
      echo " + 124750L;"
    else
      echo "    return first ? a : b;"
    fi
    echo "  }"
  done
  echo "}"
} >"$tmp/BigFrame.java"
javac --release 17 -nowarn -d "$tmp" "$here/NterpSmoke.java" "$tmp/BigFrame.java"
java -cp "$dir/r8-9.6.3.jar" com.android.tools.r8.D8 --min-api 36 --output "$tmp" "$tmp"/*.class

run() { # run <name> <flags...>: the program's stdout in $tmp/<name>.out, stderr in $tmp/<name>.err
  local name=$1 start
  shift
  start=$(date +%s%N)
  "$here/../run.sh" "$dir/out" "$@" -cp "$tmp/classes.dex" NterpSmoke >"$tmp/$name.out" 2>"$tmp/$name.err" || {
    echo "nterp-smoke.sh: $name exited $?" >&2
    cat "$tmp/$name.out" >&2
    head -50 "$tmp/$name.err" >&2
    exit 1
  }
  echo "$name: $((($(date +%s%N) - start) / 1000000)) ms"
}

run switch -Xint "$@"
for ((i = 0; i < ${SIMEE_NTERP_SMOKE_ROUNDS:-1}; i++)); do
  run nterp -Xusejit:false "$@"
  if ! diff "$tmp/switch.out" "$tmp/nterp.out"; then
    echo "nterp-smoke.sh: nterp's output differs from the switch interpreter's" >&2
    exit 1
  fi
done
cat "$tmp/nterp.out"
grep -q '^NterpSmoke: all ok$' "$tmp/nterp.out" || exit 1
echo "nterp-smoke.sh: nterp and the switch interpreter agree"
