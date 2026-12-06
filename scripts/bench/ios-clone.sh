#!/usr/bin/env bash
# iOS device creation: a clone of a golden against `simctl create`, time to a usable device and
# disk per device.
#
#   scripts/bench/ios-clone.sh [--device-type TYPE] [--runtime ID] [--simee BIN]
#                              [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# The golden is the device type's on the runtime (`simee golden ensure`: the recorded one while
# its runtime build is unchanged, else built once and kept; building it is not timed). Each
# round, for each arm in turn (the order alternating between rounds), makes one new device and
# measures, with the same boot command in both arms (`simee boot`, which returns once the device
# has booted), so only how the device came to exist differs:
#   clone   `simee clone <golden> <name>`: an APFS clone of the golden's data
#   simctl  `xcrun simctl create <name> <type> <runtime>`: a new, empty device
# Measures per arm:
#   cold: create, s               the create command alone
#   cold: create to booted, s     the create command and the new device's first boot
#   warm: boot after shutdown, s  the same device shut down, then booted again
#   disk after create, MB         the device set's volume: free space lost since before the create
#   disk after first boot, MB     the same after the first boot (the clone's shared blocks count
#                                 once, which `du` can't see; the volume's free space can)
# Disk is read from `df` on the volume holding the device set: other writers on the host move it,
# which the quiet-host gate bounds and a smoke run (--no-quiet-gate) does not. "Usable" here is
# booted, not settled (scripts/bench/ios-settle.sh and ios-farm.sh measure settling).
# Never opens or quits Simulator.app; creates only its own devices (by name prefix and UDID),
# deletes them on exit, and keeps the golden for the next run.
#
# Defaults: --device-type "iPhone 17", --runtime the newest iOS runtime installed, --simee this
# checkout's release build (built here). --quick: one round (a smoke test, not a number to
# publish).
# Reproduces docs/benchmarks.md, once it has a row for it.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
type="iPhone 17"
runtime=""
while [ $# -gt 0 ]; do
  case $1 in
    --device-type)
      type=$2
      shift 2
      ;;
    --runtime)
      runtime=$2
      shift 2
      ;;
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
ios_env
runtime=${runtime:-$(ios_runtime)}
[ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
bench_start ios-clone
simee_ready
"$BENCH_SIMEE" golden --help >/dev/null 2>&1 || bench_skip "this simee has no \`golden\` command"
export SIMEE_IN_PROCESS=1
golden=$("$BENCH_SIMEE" golden ensure "$type" "$runtime") || bench_die "simee golden ensure '$type' $runtime failed"
bench_log "golden $golden ($type, $runtime)"

# The volume the device set lives on: the directory of the golden's data.
data_path=$(xcrun simctl list devices -j | python3 -I -c '
import json, sys
for devs in json.load(sys.stdin)["devices"].values():
    for d in devs:
        if d["udid"] == sys.argv[1]:
            print(d.get("dataPath", ""))' "$golden")
[ -n "$data_path" ] || bench_die "no data path for the golden $golden"
volume=$(dirname "$data_path")
# Free space on the volume, in KB.
free_kb() {
  sync
  df -k "$volume" | awk 'NR == 2 { print $4 }'
}
# mb_since KB: megabytes of free space lost since KB.
mb_since() { awk -v a="$1" -v b="$(free_kb)" 'BEGIN { printf "%.0f\n", (a - b) / 1024 }'; }

boot() {
  local t0
  t0=$(now)
  "$BENCH_SIMEE" boot "$1" --timeout 600 >"$BENCH_WORK/boot.out" 2>&1 || {
    cat "$BENCH_WORK/boot.out" >&2
    echo failed
    return
  }
  since "$t0" 1
}

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  order=(clone simctl)
  [ $((BENCH_ROUND % 2)) = 0 ] && order=(simctl clone)
  for arm in "${order[@]}"; do
    name="simee-bench-clone-$$-$BENCH_ROUND-$arm"
    free0=$(free_kb)
    t0=$(now)
    if [ "$arm" = clone ]; then
      udid=$("$BENCH_SIMEE" clone "$golden" "$name" 2>"$BENCH_WORK/create.err" | tail -1)
    else
      udid=$(xcrun simctl create "$name" "$type" "$runtime" 2>"$BENCH_WORK/create.err")
    fi
    create_s=$(since "$t0" 1)
    if [ -z "$udid" ]; then
      cat "$BENCH_WORK/create.err" >&2
      bench_sample "$arm" "cold: create, s" failed
      continue
    fi
    bench_on_exit ios_delete "$udid"
    bench_sample "$arm" "cold: create, s" "$create_s"
    bench_sample "$arm" "disk after create, MB" "$(mb_since "$free0")"
    first=$(boot "$udid")
    if [ "$first" = failed ]; then
      bench_sample "$arm" "cold: create to booted, s" failed
    else
      bench_sample "$arm" "cold: create to booted, s" "$(awk -v a="$create_s" -v b="$first" 'BEGIN { printf "%.1f\n", a + b }')"
    fi
    bench_sample "$arm" "disk after first boot, MB" "$(mb_since "$free0")"
    ios_shutdown "$udid"
    bench_sample "$arm" "warm: boot after shutdown, s" "$(boot "$udid")"
    ios_shutdown "$udid"
    ios_delete "$udid"
  done
done
bench_finish "clone,simctl" "$type, $runtime; booted, not settled; one device at a time; disk is the device set's volume's free space."
