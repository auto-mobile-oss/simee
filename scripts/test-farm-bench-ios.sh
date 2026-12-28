#!/usr/bin/env bash
# Tests for scripts/farm-bench-ios.sh's `device_dir` (#2127): the farm's disk use is measured in
# the device set the farm used, not only the default one; its `labels_in` and `mem_reading` (#3085):
# the stock arm's label file and the footprint sampler's latest line; and scripts/bench/ios-farm.sh's
# `arm_spec` and `arm_order`: what each arm boots and in which order the rounds run them; and the
# busy-host mode (#3086): bench/lib.sh's `bench_load_json` and `--load`, ios-farm.sh's
# `--load-clones`, and summarize.py's refusal of a --load result.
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

# --- --load (#3086) ---
eval "$(sed -n '/^bench_load_json() {/,/^}/p' "$here/bench/lib.sh")"
check "load: burners alone" '{"burn_threads": 4}' "$(bench_load_json 4)"
check "load: burners and the script's background" '{"burn_threads": 0, "clones": 2}' "$(bench_load_json 0 clones=2)"
check "load: leading zeros read as decimal" '{"burn_threads": 8, "clones": 9}' "$(bench_load_json 08 clones=09)"
bench_load_json x >/dev/null
check "load: a burner count that isn't a number is refused" 1 $?
bench_load_json 2 clones=two >/dev/null
check "load: a value that isn't a number is refused" 1 $?
bench_load_json 2 'Bad"Key=1' >/dev/null
check "load: a key outside [a-z0-9_] is refused" 1 $?
bench_load_json 2 clones >/dev/null
check "load: a pair with no = is refused" 1 $?
# The option checks run before anything touches the host (no simctl, no gate, no device).
err=$(bash "$here/bench/ios-farm.sh" --load-clones 2 2>&1)
check "--load-clones without --load is refused" "2 yes" "$? $(case $err in *"needs --load"*) echo yes ;; *) echo no ;; esac)"
err=$(bash "$here/bench/ios-farm.sh" --load four 2>&1)
check "--load with a burner count that isn't a number is refused" "2 yes" "$? $(case $err in *"a burner count"*) echo yes ;; *) echo no ;; esac)"
err=$(bash "$here/bench/ios-farm.sh" --load 2 --load-clones -1 2>&1)
check "--load-clones that isn't a count is refused" "2 yes" "$? $(case $err in *"a count, 0 or more"*) echo yes ;; *) echo no ;; esac)"
# The burners stop at the first SIGINT (a background job of a script starts with SIGINT ignored,
# and each burner once held the cleanup for its 30 s grace).
cat >"$work/burn.sh" <<'SH'
. "$1"
BENCH_WORK=$2
BENCH_LOAD_BURN=1
BENCH_LOAD_RAMP=0
bench_load_start clones=0
pid=${BENCH_PIDS[0]%%|*}
t0=$SECONDS
bench_stop_pid "$pid" 30
# Still there when bench_stop_pid couldn't tell it is ours (no `ps`): it would burn a core for good. It is this
# shell's own child, so its pid can't have gone to another program.
kill -KILL "$pid" 2>/dev/null && echo alive
echo "$BENCH_LOAD $((SECONDS - t0))"
SH
burn=$(bash "$work/burn.sh" "$here/bench/lib.sh" "$work" 2>/dev/null)
check "a burner starts, is recorded, and stops at SIGINT at once" yes \
  "$(case $burn in '{"burn_threads": 1, "clones": 0} '[0-2]) echo yes ;; *) echo "no ($burn)" ;; esac)"
# summarize.py: a --load run's host record is never publishable, and check refuses it even when
# everything else passed (and even when its publishable flag was set by hand).
cat >"$work/samples" <<'TSV'
1	a	boot, s	10	1
2	a	boot, s	10.1	1
3	a	boot, s	10.2	1
TSV
echo '{"date": "d", "load1": 9, "memory": {"pressure": "normal", "compressor_mb": 10.0}}' >"$work/h0"
echo '{"date": "d", "load1": 9, "memory": {"pressure": "warn", "compressor_mb": 900.5}}' >"$work/h1"
summ() { python3 -I "$here/bench/summarize.py" "$@"; }
table=$(BENCH_GATE_STATUS="disabled (--load: a busy host on purpose)" BENCH_LOAD='{"burn_threads": 4, "clones": 2}' \
  summ finish --name t --samples "$work/samples" --host-start "$work/h0" --host-end "$work/h1" --out "$work/load.json")
check "the table says busy host, with the load and memory start to end" yes \
  "$(case $table in *'BUSY HOST ON PURPOSE (--load): {"burn_threads": 4, "clones": 2}; memory pressure normal -> warn; compressor_mb 10 -> 900.5'*) echo yes ;; *) echo no ;; esac)"
check "the host record carries the load and is not publishable" "True False" \
  "$(python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); print(r["load"] == {"burn_threads": 4, "clones": 2}, r["publishable"])' "$work/load.host.json")"
summ check "$work/load.json" >"$work/check.out"
check "summarize.py check refuses a --load result" 1 $?
check "and says it is a busy-host reading" yes "$(grep -q 'busy host on purpose (--load burn_threads 4, clones 2)' "$work/check.out" && echo yes)"
python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); r["publishable"] = True; r["not_publishable"] = []; json.dump(r, open(sys.argv[1], "w"))' "$work/load.host.json"
summ check "$work/load.host.json" >/dev/null
check "a --load record whose publishable flag was set by hand is still refused" 1 $?
# Only the flag edited: its busy-host reason is still there, and check must still refuse it.
python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); r["publishable"] = True; r["not_publishable"] = ["a busy host on purpose (--load)"]; json.dump(r, open(sys.argv[1], "w"))' "$work/load.host.json"
summ check "$work/load.host.json" >/dev/null
check "a --load record with only its publishable flag edited is still refused" 1 $?
BENCH_GATE_STATUS=passed summ finish --name t --samples "$work/samples" --host-start "$work/h0" --host-end "$work/h0" --out "$work/quiet.json" >/dev/null
summ check "$work/quiet.json" >/dev/null
check "the same samples on a quiet, gated run still pass check" 0 $?

[ "$fails" -eq 0 ]
