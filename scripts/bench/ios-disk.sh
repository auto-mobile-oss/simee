#!/usr/bin/env bash
# iOS disk growth of a clone: what a boot adds to its private bytes, with no launchd profile and
# with `--profile slim`, by directory (#2749).
#
#   scripts/bench/ios-disk.sh [--idle S] [--arms "default slim"] [--depth N] [--top K]
#                             [--device-type TYPE] [--runtime ID] [--simee BIN]
#                             [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# The golden is the device type's on the runtime (`simee golden ensure`; built once and kept, not
# timed, never booted here). Each round, for each arm in turn (the order alternating between
# rounds): `simee clone` makes a device from the golden, and the clone's files are recorded
# (scripts/bench/ios-disk.py snap). Then `simee boot --settle` (with `--profile slim` in the slim
# arm) boots it, and the files are recorded again once settled; the device then idles --idle
# seconds, is recorded again, is shut down and recorded a last time, and the clone is deleted.
# Measures per arm:
#   <stage>: private growth, MB    allocated bytes of the files new or rewritten since the clone was
#                                  made (ios-disk.py diff: a clone shares the rest with the golden)
#   <stage>: du growth, MB         `du -sk` of the clone's directory, minus its size at creation
#                                  (counts a shared block in full; the golden's size is the base)
#   <stage>: volume, MB            free space lost on the device set's volume since the clone was made
# where <stage> is settled, idle or shutdown. The per-directory table (the growth by directory,
# median over the rounds, the top --top) is printed under the result and kept as JSON beside it.
# Disk is read with the host in use: other writers on the volume move "volume", which the
# quiet-host gate bounds and a smoke run (--no-quiet-gate) does not.
# Never opens or quits Simulator.app; creates only its own devices (by name prefix and UDID),
# deletes them on exit, and keeps the golden. Boots go through $BENCH_BOOT_PREFIX when set (a
# command and its arguments, e.g. `boot-slot.sh --`).
#
# Defaults: --idle 1800 (30 minutes; --quick 30), --depth 6, --top 12, --device-type "iPhone 17",
# --runtime the newest iOS runtime installed, --simee this checkout's release build (built here).
# Reproduces docs/benchmarks.md "iOS: what a boot adds to a clone's disk".
set -uo pipefail
. "$(dirname "$0")/lib.sh"
type="iPhone 17"
runtime=""
idle=""
arms="default slim"
depth=6
top=12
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
    --idle)
      idle=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --depth)
      depth=$2
      shift 2
      ;;
    --top)
      top=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ -z "$idle" ]; then if [ "$BENCH_QUICK" = 1 ]; then idle=30; else idle=1800; fi; fi
case $idle in '' | *[!0-9]*) bench_die "--idle takes whole seconds, not '$idle'" ;; *) ;; esac
for a in $arms; do
  case $a in
    default | slim) ;;
    *) bench_die "--arms names default and slim, not '$a'" ;;
  esac
done
ios_env
runtime=${runtime:-$(ios_runtime)}
[ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
bench_start ios-disk
simee_ready
export SIMEE_IN_PROCESS=1
golden=$("$BENCH_SIMEE" golden ensure "$type" "$runtime") || bench_die "simee golden ensure '$type' $runtime failed"
bench_refuse_protected "$golden"
bench_log "golden $golden ($type, $runtime)"

# The device directory of a UDID (holds data/ and device.plist), and its volume.
device_dir() {
  local p
  p=$(xcrun simctl list devices -j | python3 -I -c '
import json, sys
for devs in json.load(sys.stdin)["devices"].values():
    for d in devs:
        if d["udid"] == sys.argv[1]:
            print(d.get("dataPath", ""))' "$1")
  [ -n "$p" ] && dirname "$p"
}
free_kb() {
  sync
  df -k "$1" | awk 'NR == 2 { print $4 }'
}
du_kb() { du -sk "$1" 2>/dev/null | awk '{ print $1 }'; }
kb_to_mb() { awk -v a="$1" 'BEGIN { printf "%.0f\n", a / 1024 }'; }

# stage ARM NAME DIR BASE_SNAPSHOT BASE_DU_KB BASE_FREE_KB: records the clone now, as stage NAME.
stage() {
  local arm=$1 name=$2 dir=$3 base=$4 du0=$5 free0=$6 out g
  g="$BENCH_WORK/$arm-$BENCH_ROUND-$name"
  python3 -I "$BENCH_DIR/ios-disk.py" snap "$dir" "$g.snap.json" >/dev/null || return 1
  out=$(python3 -I "$BENCH_DIR/ios-disk.py" diff "$base" "$g.snap.json" "$g.diff.json" --depth "$depth") || return 1
  bench_sample "$arm" "$name: private growth, MB" "$(awk -v a="${out%% *}" 'BEGIN { printf "%.0f\n", a / 1e6 }')"
  bench_sample "$arm" "$name: du growth, MB" "$(kb_to_mb $(($(du_kb "$dir") - du0)))"
  bench_sample "$arm" "$name: volume, MB" "$(kb_to_mb $((free0 - $(free_kb "$dir"))))"
  mkdir -p "$BENCH_OUT/ios-disk-diffs"
  cp "$g.diff.json" "$BENCH_OUT/ios-disk-diffs/$$-$arm-$BENCH_ROUND-$name.json"
}

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  read -ra order <<<"$arms"
  if [ $((BENCH_ROUND % 2)) = 0 ] && [ "${#order[@]}" = 2 ]; then order=("${order[1]}" "${order[0]}"); fi
  for arm in "${order[@]}"; do
    name="simee-bench-disk-$$-$BENCH_ROUND-$arm"
    udid=$("$BENCH_SIMEE" clone "$golden" "$name" 2>"$BENCH_WORK/clone.err" | tail -1)
    if [ -z "$udid" ]; then
      cat "$BENCH_WORK/clone.err" >&2
      bench_sample "$arm" "settled: private growth, MB" failed
      continue
    fi
    bench_on_exit ios_delete "$udid"
    bench_refuse_protected "$udid"
    dir=$(device_dir "$udid")
    [ -d "$dir" ] || bench_die "no device directory for $udid"
    base="$BENCH_WORK/$arm-$BENCH_ROUND-base.snap.json"
    python3 -I "$BENCH_DIR/ios-disk.py" snap "$dir" "$base" >/dev/null || bench_die "snapshot of $dir failed"
    du0=$(du_kb "$dir")
    free0=$(free_kb "$dir")
    bench_sample "$arm" "clone: du, MB" "$(kb_to_mb "$du0")"
    profile=()
    [ "$arm" = slim ] && profile=(--profile slim)
    if ${BENCH_BOOT_PREFIX:-} "$BENCH_SIMEE" boot "$udid" --settle --timeout 600 ${profile[@]+"${profile[@]}"} >"$BENCH_WORK/boot.out" 2>&1; then
      grep -q "not settled" "$BENCH_WORK/boot.out" && bench_log "$arm round $BENCH_ROUND: booted, not settled"
      stage "$arm" settled "$dir" "$base" "$du0" "$free0"
      sleep "$idle"
      stage "$arm" idle "$dir" "$base" "$du0" "$free0"
      ios_shutdown "$udid"
      stage "$arm" shutdown "$dir" "$base" "$du0" "$free0"
    else
      cat "$BENCH_WORK/boot.out" >&2
      bench_sample "$arm" "settled: private growth, MB" failed
    fi
    ios_delete "$udid"
  done
done
bench_finish "$arms" "$type, $runtime; one clone at a time; idle ${idle} s; private growth = allocated bytes of files new or rewritten since the clone (ios-disk.py)."
files=()
for a in $arms; do
  for f in "$BENCH_OUT/ios-disk-diffs/$$-$a-"*-shutdown.json; do [ -f "$f" ] && files+=("$a=$f"); done
done
[ ${#files[@]} -gt 0 ] && python3 -I "$BENCH_DIR/ios-disk.py" report --top "$top" "${files[@]}"
