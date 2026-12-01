#!/usr/bin/env bash
# Tests for scripts/ci/golden-complete.sh against golden directories built here, and a check that
# the software-mode workflow runs it before saving and after restoring:
#
#   bash scripts/ci/test-golden-complete.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
script="$here/golden-complete.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-golden-complete.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }
fails_with() { # home, text the failure must say
  ! out=$(bash "$script" "$1" 2>&1) && [[ $out == *"$2"* ]]
}

# A golden as `publish` writes it: disks, then golden.ini naming them with their sizes.
golden() { # home, name, extra ini lines...
  local home=$1 name=$2
  shift 2
  mkdir -p "$home/.simee-golden/$name"
  head -c 4096 /dev/zero >"$home/.simee-golden/$name/userdata.img"
  head -c 100 /dev/zero >"$home/.simee-golden/$name/cache.img"
  {
    echo "disks=userdata.img:4096,cache.img:100"
    echo "image=x"
    printf '%s\n' "$@"
  } >"$home/.simee-golden/$name/golden.ini"
}

h="$work/ok"
golden "$h" 36_default_x86_64_abc complete=yes
check "a complete golden passes and is named" "$(is test "$(bash "$script" "$h")" = 36_default_x86_64_abc)"

h="$work/none"
check "no .simee-golden fails" "$(is fails_with "$h" "no $h/.simee-golden")"

h="$work/empty"
mkdir -p "$h/.simee-golden/.hashes"
touch "$h/.simee-golden/x.lock"
check "only the lock and .hashes (a failed build) fails" "$(is fails_with "$h" "no complete golden")"

h="$work/unmarked"
golden "$h" g
check "a golden.ini without complete=yes fails" "$(is fails_with "$h" "not marked complete")"

h="$work/noini"
mkdir -p "$h/.simee-golden/g"
head -c 4096 /dev/zero >"$h/.simee-golden/g/userdata.img"
check "a directory with no golden.ini fails" "$(is fails_with "$h" "no golden.ini")"

h="$work/short"
golden "$h" g complete=yes
head -c 10 /dev/zero >"$h/.simee-golden/g/userdata.img"
check "a disk of the wrong size fails" "$(is fails_with "$h" "userdata.img: 10 bytes")"

h="$work/missing"
golden "$h" g complete=yes
rm "$h/.simee-golden/g/cache.img"
check "a missing disk fails" "$(is fails_with "$h" "cache.img: missing")"

h="$work/nouserdata"
golden "$h" g complete=yes
printf '%s\n' disks=cache.img:100 image=x complete=yes >"$h/.simee-golden/g/golden.ini"
check "a golden without userdata.img fails" "$(is fails_with "$h" "no userdata.img")"

h="$work/mixed"
golden "$h" good complete=yes
golden "$h" bad
check "one complete golden among others passes" "$(is test "$(bash "$script" "$h")" = good)"

# The workflow: checked before the save and after the restore, and a failed check on main drops
# the entry it restored so the next run can save a good one.
wf="$here/../../.github/workflows/software-mode.yml"
check "the pack step runs the check before tar" "$(is awk '/name: Pack the golden user data/{p=1} p&&/golden-complete.sh/{c=1} p&&/tar -cSf/{exit !c}' "$wf")"
check "the unpack step runs the check after tar" "$(is awk '/name: Unpack the golden user data/{p=1} p&&/tar -xSf/{t=1} p&&t&&/golden-complete.sh/{c=1} /name: Create the AVD/{exit !c}' "$wf")"

if [ "$fails" -gt 0 ]; then
  echo "test-golden-complete: $fails failure(s)"
  exit 1
fi
echo "test-golden-complete: all passed"
