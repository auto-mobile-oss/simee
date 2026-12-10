#!/usr/bin/env bash
# Farm benchmark for iOS simulators: boot N devices at once through simee and measure how long
# until all of them are settled, what they cost the host, and what they cost once idle.
#
#   scripts/farm-bench-ios.sh N [N...]   -> one key=value line per N and round (also bench/farm-ios-<label>-<N>-r<round>.result)
#
# Every device is created for the run (named $PREFIX<label>-<i>), booted, measured, shut down and
# deleted (KEEP=1 keeps them). Settled is judged here, from outside, the same way for every mode:
# each device's launchd_sim process tree uses under SETTLE_CPU % of one core over SETTLE_WINDOW
# seconds (CPU from each process's accumulated time in ps, so a process that exits doesn't make
# the tree look quieter). A simee `boot` that returns early or late doesn't change it.
#
# Environment (defaults in brackets):
#   SIMEE        the simee binary [target/release/simee]
#   LABEL         run label [farm]
#   PREFIX        device name prefix [perffarm-]
#   DEVICE_TYPE   [iPhone 17]   RUNTIME [com.apple.CoreSimulator.SimRuntime.iOS-27-2]
#   MODE          fresh (create) | clone (`simee clone TEMPLATE`, a shut-down device) [fresh]
#   TEMPLATE      the device to clone in MODE=clone
#   BOOT          each (one `simee boot` per device, all at once) | many (`simee boot-many`) [each]
#   K             boot-many's concurrency [unset: its default]
#   BOOT_ARGS     extra arguments for `simee boot` / `boot-many` (e.g. --settle, --profile slim)
#   ROUNDS        boot the same devices this many times (round 1 is their first boot) [1]
#   SETTLE_CPU    [10]  SETTLE_WINDOW [10]  TIMEOUT [600] seconds  IDLE_AFTER [60] seconds
#   ON_CREATE     a command run with each new device's UDID as its last argument (e.g. to record it)
#   DISABLE_LABELS a file of launchd labels (one per line, `#` comments) disabled and booted out in
#                 each device once the boot command returns (`launchctl disable` then `bootout`
#                 system/<label> through `simctl spawn`, AutoMobile's post-boot path), each device's
#                 in the background so the settle watch goes on [unset: none]
#   MEM_INTERVAL_MS the footprint sampler's interval (`simee memory-watch`, started before the boots) [1000]
#   LATE_AFTER    seconds after all settled for the late footprint reading (0: none) [0]
#   SIMEE_IOS_DEVICE_SET  the iOS device set the farm works in, as every simee command reads it
#                 (an absolute path; unset or empty: the default set). Disk use is measured there.
#   KEEP=1        don't delete the devices (they are still shut down)
#
# Memory: `mem_mb_per` is the system-wide delta (vm_stat: anonymous + wired + compressor-occupied
# pages) from before the boots to settle, divided by N: other work on the host moves it, so read
# it over several runs. `fp_mb_per` is `footprint` over every process of the devices at idle
# (dirty memory, shared pages counted once), divided by N: per-process RSS double-counts the
# runtime's shared libraries hundreds of times. `peak_mb_per`, `settled_mb_per`, `fp30_mb_per` and
# `late_mb_per` come from `simee memory-watch` (every process's phys_footprint, summed per device,
# every MEM_INTERVAL_MS): each device's peak from the boots until all settled, its footprint when all
# settled, 30 s and LATE_AFTER s later, each averaged over the devices; `host_peak_mb` is the
# devices' summed footprint at its highest sample until all settled. `-` when the simee has no
# memory-watch.
set -uo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
SIMEE=${SIMEE:-$repo/target/release/simee}
LABEL=${LABEL:-farm}; PREFIX=${PREFIX:-perffarm-}
DEVICE_TYPE=${DEVICE_TYPE:-iPhone 17}; RUNTIME=${RUNTIME:-com.apple.CoreSimulator.SimRuntime.iOS-27-2}
MODE=${MODE:-fresh}; BOOT=${BOOT:-each}; BOOT_ARGS=${BOOT_ARGS:-}; ROUNDS=${ROUNDS:-1}
SETTLE_CPU=${SETTLE_CPU:-10}; SETTLE_WINDOW=${SETTLE_WINDOW:-10}; TIMEOUT=${TIMEOUT:-600}; IDLE_AFTER=${IDLE_AFTER:-60}
DISABLE_LABELS=${DISABLE_LABELS:-}; MEM_INTERVAL_MS=${MEM_INTERVAL_MS:-1000}; LATE_AFTER=${LATE_AFTER:-0}
[ $# -ge 1 ] || { sed -n '2,6p' "$0" >&2; exit 2; }
[ -x "$SIMEE" ] || { echo "no simee at $SIMEE (cargo build --release -p simee)" >&2; exit 2; }
out="$repo/bench"; mkdir -p "$out"
work=$(mktemp -d "${TMPDIR:-/tmp}/farm-bench.XXXXXX")
udids=()
# However the run ends (EXIT, Ctrl-C, TERM): stop the simee processes this shell started, shut
# down and delete the simulators it created (udids), nothing else. KEEP=1 leaves the devices.
on_exit() {
  trap - EXIT INT TERM
  local j
  for j in $(jobs -p); do kill -INT "$j" 2>/dev/null; done
  # The footprint sampler, a background job, ignores SIGINT.
  [ -n "${mem_pid:-}" ] && kill -TERM "$mem_pid" 2>/dev/null
  wait 2>/dev/null
  cleanup_devices >&2
}

# The device set the farm works in: $SIMEE_IOS_DEVICE_SET as every simee command reads it (an
# absolute path), else the default set. A relative path or `/` is refused, as simee does.
set_dir() {
  local set=${SIMEE_IOS_DEVICE_SET:-}
  if [ -z "$set" ]; then
    echo "$HOME/Library/Developer/CoreSimulator/Devices"
    return
  fi
  if [ "${set#/}" = "$set" ] || [ -z "${set#"${set%%[!/]*}"}" ]; then
    echo "SIMEE_IOS_DEVICE_SET must be an absolute path to a device set's directory, not $set" >&2
    return 1
  fi
  echo "${set%/}"
}
# The directory of device $1 in the farm's device set.
device_dir() {
  local set
  set=$(set_dir) || return 1
  echo "$set/$1"
}
# Used space, MB, of the volume the farm's device set is on (its nearest existing ancestor: the
# set is made by the first `create`).
disk_used_mb() {
  local d
  d=$(set_dir) || return 1
  while [ ! -d "$d" ] && [ "$d" != / ]; do d=$(dirname "$d"); done
  df -m "$d" | awk 'NR == 2 { print $3 }'
}

now() { perl -MTime::HiRes=time -e 'printf "%.3f\n", time'; }
# Sleeps until $1 seconds after the time $2 (now()'s); at once when that has passed.
sleep_until() {
  local d; d=$(awk -v a="$(now)" -v t="$2" -v s="$1" 'BEGIN { d = t + s - a; printf "%.3f\n", (d > 0 ? d : 0) }')
  sleep "$d"
}
# The labels in file $1: one per line, blanks and `#` comments left out.
labels_in() { sed 's/#.*//; s/[[:space:]]//g; /^$/d' "$1"; }
# Disables and boots out each label of DISABLE_LABELS in device $1, as AutoMobile's post-boot path
# does (simctl spawn launchctl), in the farm's device set. Prints how many it disabled.
disable_labels() {
  local set l ok=0 set_args=()
  set=${SIMEE_IOS_DEVICE_SET:-}
  [ -n "$set" ] && set_args=(--set "$set")
  for l in $(labels_in "$DISABLE_LABELS"); do
    xcrun simctl ${set_args[@]+"${set_args[@]}"} spawn "$1" launchctl disable "system/$l" && ok=$((ok + 1))
    # A job that isn't loaded has nothing to boot out.
    xcrun simctl ${set_args[@]+"${set_args[@]}"} spawn "$1" launchctl bootout "system/$l" 2>/dev/null
  done
  echo "$1 disabled $ok"
}
# memory-watch's latest line in file $1 for $2 devices: "PEAK SETTLED HOST_PEAK", MB: the devices'
# peaks and current footprints averaged over the $2 devices, and the host's peak; `- - -` when there
# is no line yet.
mem_reading() {
  python3 -I -c '
import json, sys
lines = [l for l in open(sys.argv[1], encoding="utf-8") if l.strip()]
n = int(sys.argv[2])
if not lines or n <= 0:
    print("- - -")
    sys.exit()
p = json.loads(lines[-1])
mb = lambda b: b / 1048576
devs = p.get("devices", {}).values()
print("%d %d %d" % (mb(sum(d["peak_bytes"] for d in devs)) / n, mb(sum(d["bytes"] for d in devs)) / n, mb(p["host"]["peak_bytes"])))' "$1" "$2" 2>/dev/null || echo "- - -"
}
since() { awk -v a="$(now)" -v b="$1" 'BEGIN { printf "%.1f\n", a - b }'; }
# System memory in use, MB: anonymous + wired + compressor-occupied pages.
mem_mb() {
  vm_stat | awk '/page size of/ { ps = $8 } /^Anonymous pages/ { a = $3 } /^Pages wired down/ { w = $4 }
    /^Pages occupied by compressor/ { c = $5 } END { printf "%d\n", (a + w + c) * ps / 1048576 }'
}
# A ps snapshot (pid ppid time args) into file $1.
snap() { ps -Ao pid=,ppid=,time=,args= > "$1"; }
# Per device in udids (from snapshot $2, against the earlier snapshot $1): UDID, CPU seconds its
# tree used in between (each process's increase; a new process counts all its time), process
# count, and the tree's pids (comma-separated). A device with no launchd_sim yet: UDID 0 0 -.
trees() {
  awk -v list="${udids[*]}" '
    function secs(t,   n, p, s, i, d) { d = 0; if (index(t, "-")) { split(t, p, "-"); d = p[1]; t = p[2] }
      n = split(t, p, ":"); s = 0; for (i = 1; i <= n; i++) s = s * 60 + p[i]; return d * 86400 + s }
    BEGIN { nu = split(list, udids, " ") }
    FNR == NR { before[$1] = secs($3); next }
    { pid = $1; ppid[pid] = $2; cpu[pid] = secs($3); pids[++np] = pid
      if ($4 == "launchd_sim" || $4 ~ /\/launchd_sim$/) for (u = 1; u <= nu; u++) if (index($0, "/" udids[u] "/")) root[udids[u]] = pid }
    END {
      for (u = 1; u <= nu; u++) {
        d = udids[u]
        if (!(d in root)) { print d, 0, 0, "-"; continue }
        delete in_tree; in_tree[root[d]] = 1; changed = 1
        while (changed) { changed = 0; for (i = 1; i <= np; i++) { p = pids[i]; if (!(p in in_tree) && (ppid[p] in in_tree)) { in_tree[p] = 1; changed = 1 } } }
        c = 0; n = 0; pl = ""
        for (p in in_tree) { used = cpu[p] - ((p in before) ? before[p] : 0); if (used > 0) c += used; n++; pl = pl (pl == "" ? "" : ",") p }
        printf "%s %.2f %d %s\n", d, c, n, pl
      }
    }' "$1" "$2"
}
# Sum over devices of tree CPU % (of one core) over the next $1 seconds.
cpu_over() {
  snap "$work/a"; sleep "$1"; snap "$work/b"
  trees "$work/a" "$work/b" | awk -v s="$1" '{ t += $2 } END { printf "%.0f\n", 100 * t / s }'
}
# footprint of every process of the devices, MB (shared pages once).
footprint_mb() {
  snap "$work/a"; snap "$work/b"
  local p; p=$(trees "$work/a" "$work/b" | awk '$4 != "-" { gsub(",", " ", $4); printf "%s ", $4 }')
  [ -n "$p" ] || { echo 0; return; }
  # shellcheck disable=SC2086
  footprint --noCategories $p 2>/dev/null | awk '/Summary Footprint:/ { v = $3; if ($4 == "GB") v *= 1024; if ($4 == "KB") v /= 1024; printf "%d\n", v }'
}
shutdown_all() {
  for u in ${udids[@]+"${udids[@]}"}; do
    "$SIMEE" shutdown "$u" 2>&1 | grep -v 'current state: Shutdown' | tail -1
  done
  for u in ${udids[@]+"${udids[@]}"}; do
    for _ in $(seq 1 30); do
      "$SIMEE" list --platform ios | grep -qF "($u) (Shutdown)" && break
      sleep 1
    done
  done
}
cleanup_devices() {
  shutdown_all
  [ "${KEEP:-0}" = 1 ] && return
  for u in ${udids[@]+"${udids[@]}"}; do
    if "$SIMEE" delete "$u"; then echo "deleted $u"; else echo "delete $u FAILED"; fi
  done
}

trap on_exit EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Boots every device in udids, waits until all are settled (or TIMEOUT), measures; prints the line.
measure() {
  local n=$1 round=$2 t0 p pids=() fails=0 booted_s="" t cur prev=$work/prev mem0 mem1 mem2
  rm -f "$work"/hist-* "$work"/settled-* "$work/trace"
  mem0=$(mem_mb)
  # The footprint sampler, from before the boots: a device's lines start when its tree does.
  # mem_pid is global: on_exit stops the sampler too.
  local mem_file=$work/mem.jsonl disablers=()
  mem_pid=""
  : > "$mem_file"
  if "$SIMEE" memory-watch --help >/dev/null 2>&1; then
    "$SIMEE" memory-watch "${udids[@]}" --interval-ms "$MEM_INTERVAL_MS" > "$mem_file" 2>"$work/mem.err" &
    mem_pid=$!
  fi
  snap "$prev"; t0=$(now)
  if [ "$BOOT" = many ]; then
    # shellcheck disable=SC2086
    "$SIMEE" boot-many "${udids[@]}" ${K:+-j "$K"} --timeout "$TIMEOUT" $BOOT_ARGS > "$work/many.out" 2>&1 &
    pids+=($!)
  else
    for u in "${udids[@]}"; do
      # shellcheck disable=SC2086
      "$SIMEE" boot "$u" --timeout "$TIMEOUT" $BOOT_ARGS > "$work/boot-$u.out" 2>&1 &
      pids+=($!)
    done
  fi
  # Settle watch, once a second. Per device (bash 3.2 has no associative arrays):
  # $work/hist-<udid> (recent dt:used intervals) and $work/settled-<udid> (its settle time).
  local deadline tp=$t0
  deadline=$(awk -v a="$t0" -v t="$TIMEOUT" 'BEGIN { printf "%.3f\n", a + t }')
  while :; do
    sleep 1
    cur=$work/cur; snap "$cur"; t=$(now)
    if [ -z "$booted_s" ]; then
      alive=0; for p in "${pids[@]}"; do kill -0 "$p" 2>/dev/null && alive=1; done
      if [ $alive = 0 ]; then
        booted_s=$(since "$t0")
        if [ -n "$DISABLE_LABELS" ]; then
          for u in "${udids[@]}"; do disable_labels "$u" >> "$work/disabled" 2>&1 & disablers+=($!); done
        fi
      fi
    fi
    while read -r u used nproc _; do
      [ -f "$work/settled-$u" ] && continue
      [ "$nproc" -gt 0 ] || continue
      pct=$(awk -v c="$used" -v a="$t" -v b="$tp" 'BEGIN { printf "%d\n", 100 * c / (a - b) }')
      # The window is in seconds, not samples: under load one pass of this loop can take many
      # seconds. Entries are dt:used; the oldest goes once the rest still span the window.
      h=$(echo "$(cat "$work/hist-$u" 2>/dev/null) $(awk -v a="$t" -v b="$tp" -v c="$used" 'BEGIN { printf "%.3f:%.3f", a - b, c }')" | awk -v w="$SETTLE_WINDOW" '
        { n = NF; span = 0; for (i = 1; i <= n; i++) { split($i, e, ":"); dt[i] = e[1]; span += e[1] }
          s = 1; while (s < n && span - dt[s] >= w) { span -= dt[s]; s++ }
          o = ""; for (i = s; i <= n; i++) o = o " " $i; print o }')
      echo "$h" > "$work/hist-$u"
      echo "$u $(awk -v a="$t" -v b="$t0" 'BEGIN { printf "%.1f", a - b }') $pct $nproc" >> "$work/trace"
      if echo "$h" | awk -v m="$SETTLE_CPU" -v w="$SETTLE_WINDOW" '{ span = 0; used = 0; for (i = 1; i <= NF; i++) { split($i, e, ":"); span += e[1]; used += e[2] }
           exit !(span >= w && 100 * used / span < m) }'; then
        # When it was known to be settled: the end of its first quiet window (as `boot --settle --settle-cpu all`: this script judges all CPU, `boot --settle` now only foreground).
        since "$t0" > "$work/settled-$u"
      fi
    done < <(trees "$prev" "$cur")
    mv "$cur" "$prev"; tp=$t
    [ "$(find "$work" -name 'settled-*' | wc -l | tr -d ' ')" -ge "${#udids[@]}" ] && break
    awk -v a="$t" -v d="$deadline" 'BEGIN { exit !(a > d) }' && break
  done
  local all_s t_settled; all_s=$(since "$t0"); t_settled=$(now)
  local peak settled host_peak fp30 late=""
  read -r peak settled host_peak <<<"$(mem_reading "$mem_file" "${#udids[@]}")"
  for p in "${pids[@]}"; do wait "$p" || fails=$((fails + 1)); done
  [ -z "$booted_s" ] && booted_s=$(since "$t0")
  local unsettled=$(( ${#udids[@]} - $(find "$work" -name 'settled-*' | wc -l) ))
  mem1=$(mem_mb)
  local procs cpu_settle cpu_idle fp st
  snap "$work/a"; procs=$(trees "$work/a" "$work/a" | awk '{ n += $3; c++ } END { if (c) printf "%d\n", n / c; else print 0 }')
  cpu_settle=$(cpu_over 5)
  sleep_until 30 "$t_settled"
  read -r _ fp30 _ <<<"$(mem_reading "$mem_file" "${#udids[@]}")"
  sleep_until $((IDLE_AFTER + 5)) "$t_settled"
  cpu_idle=$(cpu_over 5)
  mem2=$(mem_mb)
  fp=$(footprint_mb)
  if [ "$LATE_AFTER" -gt 0 ]; then
    sleep_until "$LATE_AFTER" "$t_settled"
    read -r _ late _ <<<"$(mem_reading "$mem_file" "${#udids[@]}")"
  fi
  # TERM: a background job of a script ignores SIGINT.
  [ -n "$mem_pid" ] && kill -TERM "$mem_pid" 2>/dev/null
  mem_pid=""
  for p in ${disablers[@]+"${disablers[@]}"}; do wait "$p"; done
  # Per-device settle times (seconds from the start of the boots), sorted.
  st=$(cat "$work"/settled-* 2>/dev/null | sort -n | paste -sd, -)
  local c=${#udids[@]}
  line="label=$LABEL mode=$MODE boot=$BOOT k=${K:-} args=\"$BOOT_ARGS\" n=$c round=$round create_s=$create_s data_mb_per=$(( c ? data_mb / c : 0 )) disk_mb_per=$(( c ? disk_mb / c : 0 ))"
  line+=" boot_returned_s=$booted_s all_settled_s=$all_s settle_s=[$st] unsettled=$unsettled boot_failures=$fails"
  line+=" mem_mb_per=$(( c ? (mem1 - mem0) / c : 0 )) mem_mb_per_idle=$(( c ? (mem2 - mem0) / c : 0 )) fp_mb_per=$(( c ? ${fp:-0} / c : 0 ))"
  line+=" procs_per=$procs cpu_pct_settle=$cpu_settle cpu_pct_idle${IDLE_AFTER}s=$cpu_idle"
  line+=" mem_interval_ms=$MEM_INTERVAL_MS peak_mb_per=$peak host_peak_mb=$host_peak settled_mb_per=$settled fp30_mb_per=$fp30"
  [ "$LATE_AFTER" -gt 0 ] && line+=" late_s=$LATE_AFTER late_mb_per=$late"
  [ -n "$DISABLE_LABELS" ] && line+=" disabled=[$(awk '$2 == "disabled" { print $3 }' "$work/disabled" 2>/dev/null | paste -sd, -)]"
  echo "$line" | tee "$out/farm-ios-$LABEL-$n-r$round.result"
  cp "$work/trace" "$out/farm-ios-$LABEL-$n-r$round.trace" 2>/dev/null
  [ "$BOOT" = many ] && cp "$work/many.out" "$out/farm-ios-$LABEL-$n-r$round.boot-many" 2>/dev/null
  cp "$mem_file" "$out/farm-ios-$LABEL-$n-r$round.mem.jsonl" 2>/dev/null
  return 0
}

for n in "$@"; do
  udids=()
  disk0=$(disk_used_mb) || exit 2
  t_create=$(now)
  for i in $(seq 1 "$n"); do
    name="$PREFIX$LABEL-$i"
    case "$MODE" in
      fresh) u=$("$SIMEE" create "$name" "$DEVICE_TYPE" "$RUNTIME" 2>&1 | tail -1) ;;
      clone) u=$("$SIMEE" clone "${TEMPLATE:?MODE=clone needs TEMPLATE}" "$name" 2>&1 | tail -1) ;;
      *) echo "MODE must be fresh or clone" >&2; exit 2 ;;
    esac
    [[ "$u" =~ ^[0-9A-F-]{36}$ ]] || { echo "create $name failed: $u" >&2; continue; }
    udids+=("$u"); echo "created $name $u" >&2
    if [ -n "${ON_CREATE:-}" ]; then $ON_CREATE "$u" >&2; fi
  done
  create_s=$(since "$t_create")
  # Disk: `du` of each device's directory (an APFS clone's shared blocks count in full) and the
  # volume's used space before and after creating them (what the copies really took).
  disk_mb=$(( $(disk_used_mb) - disk0 ))
  data_mb=0
  for u in "${udids[@]}"; do
    dir=$(device_dir "$u") || exit 2
    sz=$(du -sm "$dir" | cut -f1)
    [ -n "$sz" ] || echo "no device directory $dir: its size isn't counted" >&2
    data_mb=$((data_mb + ${sz:-0}))
  done
  for round in $(seq 1 "$ROUNDS"); do
    measure "$n" "$round"
    [ "$round" -lt "$ROUNDS" ] && shutdown_all >&2
  done
  cleanup_devices >&2
  udids=()
done
