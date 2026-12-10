#!/usr/bin/env bash
# Tests for scripts/farm-bench-ios.sh's `device_dir` (#2127): the farm's disk use is measured in
# the device set the farm used, not only the default one; its `labels_in` and `mem_reading` (#3085):
# the stock arm's label file and the footprint sampler's latest line; and scripts/bench/ios-farm.sh's
# `arm_spec` and `arm_order`: what each arm boots and in which order the rounds run them.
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

eval "$(sed -n '/^now() {/p;/^sleep_until() {/,/^}/p;/^labels_in() {/,/^}/p;/^mem_reading() {/,/^}/p' "$here/farm-bench-ios.sh")"
eval "$(sed -n '/^arm_spec() {/,/^}/p;/^arm_order() {/,/^}/p' "$here/bench/ios-farm.sh")"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-farm-bench-ios.XXXXXX")
trap 'rm -rf "$work"' EXIT
# sleep_until: a time already past returns at once, without an error (BSD awk once refused its
# expression, and every reading after settle was taken at once).
# shellcheck disable=SC2329 # sleep_until, which the eval above defines, calls it
sleep() { echo "sleep $*"; }
check "a past time sleeps 0" "sleep 0.000" "$(sleep_until 1 1)"
check "a future time sleeps the rest" 1 "$(sleep_until 3600 "$(now)" | awk '{ print ($2 > 3590 && $2 <= 3600) }')"
unset -f sleep
printf '# a comment\ncom.apple.a\n\n  com.apple.b  # why\n' >"$work/labels"
check "labels: comments and blanks left out" "com.apple.a com.apple.b" "$(labels_in "$work/labels" | paste -sd' ' -)"
check "the shipped labels file has 23 labels" 23 "$(labels_in "$here/bench/ios-cpu-plus.labels" | wc -l | tr -d ' ')"

M=1048576
: >"$work/mem"
check "no sample yet: empty fields" "- - -" "$(mem_reading "$work/mem" 2)"
{
  echo '{"interval_ms":1000,"samples":1,"at_ms":0,"host":{"bytes":1,"peak_bytes":1,"peak_at_ms":0,"samples":1},"devices":{}}'
  printf '{"interval_ms":1000,"samples":2,"at_ms":1000,"host":{"bytes":%d,"peak_bytes":%d,"peak_at_ms":1000,"samples":2},"devices":{"A":{"bytes":%d,"peak_bytes":%d,"peak_at_ms":1000,"samples":1},"B":{"bytes":%d,"peak_bytes":%d,"peak_at_ms":1000,"samples":1}}}\n' \
    $((1000 * M)) $((1500 * M)) $((400 * M)) $((900 * M)) $((600 * M)) $((700 * M))
} >"$work/mem"
check "the latest line: peaks and now averaged per device, the host's peak" "800 500 1500" "$(mem_reading "$work/mem" 2)"
check "averaged over the devices asked for, one not started yet included" "533 333 1500" "$(mem_reading "$work/mem" 3)"

check "default: plain golden, no profile" "plain - 0" "$(arm_spec default)"
check "slim: plain golden, slim boot" "plain --profile=slim 0" "$(arm_spec slim)"
check "slim-golden: slim golden, slim boot" "slim --profile=slim 0" "$(arm_spec slim-golden)"
check "stock-cpu-plus: plain golden, disables after boot" "plain - 1" "$(arm_spec stock-cpu-plus)"
arm_spec nope >/dev/null
check "an unknown arm is refused" 1 $?
check "odd rounds run the arms as given" "a b c" "$(arm_order 1 a b c | paste -sd' ' -)"
check "even rounds reverse them" "c b a" "$(arm_order 2 a b c | paste -sd' ' -)"

[ "$fails" -eq 0 ]
