#!/usr/bin/env bash
# Tests for scripts/farm-bench-ios.sh's `device_dir` (#2127): the farm's disk use is measured in
# the device set the farm used, not only the default one.
#
#   scripts/test-farm-bench-ios.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fails=0
check() { # description, expected, actual
  if [ "$2" = "$3" ]; then echo "ok   $1"; else
    echo "FAIL $1: want '$2', got '$3'"
    fails=$((fails + 1))
  fi
}
eval "$(sed -n '/^set_dir() {/,/^}/p;/^device_dir() {/,/^}/p' "$here/farm-bench-ios.sh")"
HOME=/home/u
U=AAAAAAAA-0000-0000-0000-000000000000

unset SIMEE_IOS_DEVICE_SET
check "unset: the default set" "/home/u/Library/Developer/CoreSimulator/Devices/$U" "$(device_dir "$U")"
SIMEE_IOS_DEVICE_SET=
check "empty: the default set" "/home/u/Library/Developer/CoreSimulator/Devices/$U" "$(device_dir "$U")"
SIMEE_IOS_DEVICE_SET=/farm/set
check "a set" "/farm/set/$U" "$(device_dir "$U")"
SIMEE_IOS_DEVICE_SET=/farm/set/
check "a trailing slash" "/farm/set/$U" "$(device_dir "$U")"
# shellcheck disable=SC2034 # read by device_dir, which the eval above defines
SIMEE_IOS_DEVICE_SET=/
device_dir "$U" >/dev/null 2>&1
check "the root is refused" 1 $?
# shellcheck disable=SC2034 # read by device_dir, which the eval above defines
SIMEE_IOS_DEVICE_SET=//
device_dir "$U" >/dev/null 2>&1
check "slashes alone are refused" 1 $?
# shellcheck disable=SC2034 # read by device_dir, which the eval above defines
SIMEE_IOS_DEVICE_SET=relative/set
device_dir "$U" >/dev/null 2>&1
check "a relative set is refused" 1 $?

[ "$fails" -eq 0 ]
