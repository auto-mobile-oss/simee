#!/usr/bin/env bash
# Tests for android-farm.sh's options with no device, no emulator and no build: a bad --arm or
# --prefix is refused (status 2, a message naming it) before the host is gated or anything is
# built, and --help lists --arm and --prefix.
#
#   scripts/bench/test-android-farm.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
refused() { # expected message, options...
  local want=$1 out rc
  shift
  out=$("$here/android-farm.sh" --emu /bin/true --no-quiet-gate "$@" 2>&1)
  rc=$?
  if [ "$rc" = 2 ] && grep -q -- "$want" <<<"$out"; then echo ok; fi
}
check "--arm needs NAME=VALUE words" "$(refused "is not NAME=VALUE" --arm "farm:SIMEE_EMU_QOS")"
check "--arm refuses a name with a slash" "$(refused "the name takes" --arm "a/b:X=1")"
check "--arm refuses an empty name" "$(refused "the name takes" --arm ":X=1")"
check "--arm refuses a repeated name" "$(refused "given twice" --arm a:X=1 --arm a:X=2)"
check "--arm refuses a value with a space" "$(refused "is not NAME=VALUE" --arm "a:1X=1")"
check "--prefix refuses a slash" "$(refused "--prefix takes" --prefix "../x")"
check "--prefix refuses an empty value" "$(refused "--prefix takes" --prefix "")"
help=$("$here/android-farm.sh" --help 2>&1)
check "--help lists --arm and --prefix" "$(if grep -q -- '--arm NAME' <<<"$help" && grep -q -- '--prefix P' <<<"$help"; then echo ok; fi)"
[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
