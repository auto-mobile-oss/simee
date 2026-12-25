#!/usr/bin/env bash
# Tests for qemu-arms.sh's command-line edits (qemu_wrap.py) and options, with no QEMU and no device.
#
#   scripts/bench/test-qemu-arms.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-qemu-arms.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, command...
  local what=$1
  shift
  if "$@"; then echo "ok   $what"; else
    echo "FAIL $what"
    fails=$((fails + 1))
  fi
}
has() { grep -qxF -- "$1" <<<"$out"; }
lacks() { ! grep -qF -- "$1" <<<"$out"; }

# A QEMU that prints its arguments, one a line.
printf '#!/bin/sh\nprintf "%%s\\n" "$@"\n' >"$work/qemu"
chmod +x "$work/qemu"
wrap() { python3 -I "$here/qemu_wrap.py" "$work/w" "$work/mon" "$1" 2>&1; }
# shellcheck disable=SC2054 # the commas are QEMU's
guest=(-accel tcg,thread=multi -cpu max,-erms -kernel k -append "a=1 clocksource=pit b" -m 1)

wrap "$work/qemu" || exit 1
out=$("$work/w" "${guest[@]}")
check "no edits: emu's arguments stay" has "max,-erms"
check "the monitor socket is added" has "unix:$work/mon,server=on,wait=off"
out=$("$work/w" -version)
check "a call that boots nothing is passed on as it is" [ "$out" = "-version" ]
wrap "$work/qemu;cpu=+invtsc,vendor=GenuineIntel;drop=clocksource=pit;append=tsc=reliable quiet;accel=tb-size=64;arg=-perfmap" || exit 1
out=$("$work/w" "${guest[@]}")
check "cpu= extends -cpu" has "max,-erms,+invtsc,vendor=GenuineIntel"
check "drop= and append= edit the kernel's words" has "a=1 b tsc=reliable quiet"
check "accel= extends -accel" has "tcg,thread=multi,tb-size=64"
check "arg= adds an argument" has "-perfmap"
check "the dropped word is gone" lacks "clocksource=pit"
wrap "$work/qemu;model=Nehalem;cpu=+invtsc" || exit 1
out=$("$work/w" "${guest[@]}")
check "model= replaces the CPU model and keeps its flags" has "Nehalem,-erms,+invtsc"
out=$(wrap "$work/qemu;nonsense=1")
check "an unknown edit is refused" grep -q "expected model=" <<<"$out"
out=$(wrap "$work/none")
check "a missing QEMU is refused" grep -q "no program at" <<<"$out"
out=$("$here/qemu-arms.sh" --no-quiet-gate 2>&1)
check "no arm is refused" grep -q "name at least one arm" <<<"$out"
out=$("$here/qemu-arms.sh" --arm "bad name=$work/qemu" 2>&1)
check "a bad arm name is refused" grep -q "arm name" <<<"$out"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
