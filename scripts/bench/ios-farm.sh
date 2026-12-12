#!/usr/bin/env bash
# iOS farm: clones of one booted-once template booted K at a time, in several arms, until every one
# is settled, with each device's memory from the boots on.
#
#   scripts/bench/ios-farm.sh [--n N] [--k K] [--profiles "default slim"] [--device-type TYPE]
#                             [--runtime ID] [--simee BIN] [--prefix P] [--own-goldens]
#                             [--late S] [--interval-ms MS] [--stock-labels FILE]
#                             [--load T [--load-clones C]] [--rounds N] [--quick] [--out DIR]
#
# Arms (--profiles, in order, reversed on even rounds):
#   default         clones of the plain golden, no profile.
#   slim            clones of the plain golden, booted with --profile slim (disables written before boot).
#   slim-golden     clones of the slim golden (`golden ensure --profile slim`), booted with --profile slim.
#   stock-cpu-plus  the stock path: clones of the plain golden, no profile, then once the boot returns
#                   each label of --stock-labels disabled and booted out through `simctl spawn
#                   launchctl` (AutoMobile's post-boot path; scripts/bench/ios-cpu-plus.labels says
#                   where its labels come from).
# #3085's comparison: --profiles "stock-cpu-plus slim-golden slim default" --late 300.
#
# Busy host (#3086): --load T skips the quiet gate on purpose and runs T CPU burners (lib.sh);
# --load-clones C adds C clones of the plain golden (the slim one when no arm uses the plain),
# booted one at a time and settled (`simee boot --settle`) before the first arm and kept booted to
# the end. The host record's `load` says {"burn_threads": T, "clones": C}, with memory pressure,
# compressor and swap at the start (once the load is up) and the end. The result is a busy-host
# reading: summarize.py check refuses it for docs/benchmarks.md. #3086's smoke:
#   --profiles "slim-golden stock-cpu-plus" --n 2 --k 2 --load 4 --load-clones 2 --own-goldens
#
# A golden is the device type's on the runtime (`simee golden ensure`). The plain one is the recorded
# golden (kept for the next run) unless --own-goldens; the slim golden, and with --own-goldens both,
# are built for this run under a private state directory (so the recorded golden is never rebuilt to
# another recipe), named <prefix><pid>-golden-<recipe>, and deleted at the end. A simee without
# `golden` gets the old per-run template instead: created, booted once until settled (`simee boot
# --settle`), shut down, deleted at the end (no slim-golden arm then).
# Each round, for each arm, runs scripts/farm-bench-ios.sh with MODE=clone BOOT=many: it clones the
# template N times (`simee clone`, named <prefix><pid>-r<round>-<arm>-<i>), boots the clones with
# `simee boot-many -j K`, samples their footprint every --interval-ms (1000) with `simee
# memory-watch`, judges each settled from outside (its launchd_sim tree under 10% of a core for
# 10 s), measures them and deletes them. Per run: seconds until all settled (or how many didn't
# within 600 s); footprint per device (`footprint`, dirty memory with shared pages once, 60 s
# after settling); the sampler's phys_footprint per device: its peak from the boots until all
# settled, at settle, 30 s after and --late seconds after (0: not read); the devices' summed peak;
# processes per device; the devices' CPU 60 s after settling.
#
# Defaults: --n 8, --k 4, --device-type "iPhone 17", --runtime the newest iOS runtime, --prefix
# simee-bench-farm-, --stock-labels scripts/bench/ios-cpu-plus.labels.
# --quick: --n 1, one round. Every simee call runs in its own process (SIMEE_IN_PROCESS=1).
# Reproduces docs/benchmarks.md "iOS: simee against simctl", the farm table (default against
# slim), and docs/farm.md's settle tables.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
n=""
k=4
profiles="default slim"
type="iPhone 17"
runtime=""
prefix="simee-bench-farm-"
own_goldens=0
late=0
interval_ms=1000
stock_labels="$(dirname "$0")/ios-cpu-plus.labels"
load_clones=0
while [ $# -gt 0 ]; do
  case $1 in
    --n)
      n=$2
      shift 2
      ;;
    --k)
      k=$2
      shift 2
      ;;
    --profiles)
      profiles=$2
      shift 2
      ;;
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
    --prefix)
      prefix=$2
      shift 2
      ;;
    --own-goldens)
      own_goldens=1
      shift
      ;;
    --late)
      late=$2
      shift 2
      ;;
    --interval-ms)
      interval_ms=$2
      shift 2
      ;;
    --stock-labels)
      stock_labels=$2
      shift 2
      ;;
    --load-clones)
      load_clones=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 1 ] && n=${n:-1}
n=${n:-8}
# arm_spec ARM: "GOLDEN BOOT_ARGS DISABLES" for an arm: the golden's recipe (plain or slim), the
# boot's profile argument (- for none) and whether the stock labels are disabled after boot (0/1).
arm_spec() {
  case $1 in
    default) echo "plain - 0" ;;
    slim) echo "plain --profile=slim 0" ;;
    slim-golden) echo "slim --profile=slim 0" ;;
    stock-cpu-plus) echo "plain - 1" ;;
    *) return 1 ;;
  esac
}
# arm_order ROUND ARM...: the arms in the order round ROUND runs them: as given, reversed on even rounds.
arm_order() {
  local r=$1 i
  shift
  if [ $((r % 2)) = 0 ]; then
    for ((i = $#; i >= 1; i--)); do printf '%s\n' "${!i}"; done
  else
    printf '%s\n' "$@"
  fi
}
read -r -a profile_list <<<"$profiles"
for p in "${profile_list[@]}"; do arm_spec "$p" >/dev/null || bench_die "unknown arm '$p' (default, slim, slim-golden, stock-cpu-plus)"; done
case $load_clones in '' | *[!0-9]*) bench_die "--load-clones $load_clones: a count, 0 or more" ;; *) ;; esac
[ "$load_clones" -gt 0 ] && [ -z "$BENCH_LOAD_BURN" ] && bench_die "--load-clones needs --load T (a busy-host run; T may be 0)"
# The load starts once the goldens are built and the load clones settled (below), not at bench_start.
BENCH_LOAD_DEFER=1
case " $profiles " in *" stock-cpu-plus "*) [ -r "$stock_labels" ] || bench_die "no labels file $stock_labels" ;; *) ;; esac
ios_env
runtime=${runtime:-$(ios_runtime)}
[ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
bench_start ios-farm
simee_ready
export SIMEE_IN_PROCESS=1
# On any exit (Ctrl-C included) shut down and delete the clones this run's farm-bench-ios.sh made,
# found by this run's own $$-unique name prefix, by UDID. Registered before the template so it
# runs first (cleanup is in reverse order). Other simulators are never matched.
farm_prefix="$prefix$$-"
sweep_clones() {
  local u
  for u in $(xcrun simctl list devices -j | python3 -I -c '
import json, sys
for devs in json.load(sys.stdin)["devices"].values():
    for d in devs:
        if d["name"].startswith(sys.argv[1]):
            print(d["udid"])' "$farm_prefix"); do
    ios_delete "$u"
  done
}
bench_on_exit sweep_clones
has_golden=0
"$BENCH_SIMEE" golden --help >/dev/null 2>&1 && has_golden=1
# golden RECIPE: the UDID of the golden for recipe plain or slim (see the header).
golden() {
  local state="" args=()
  if [ "$1" = slim ] || [ "$own_goldens" = 1 ]; then
    state="$BENCH_WORK/state-$1"
    mkdir -p "$state"
    args+=(--name "${farm_prefix}golden-$1")
  fi
  [ "$1" = slim ] && args+=(--profile slim)
  if [ -n "$state" ]; then
    SIMEE_STATE_DIR=$state "$BENCH_SIMEE" golden ensure "$type" "$runtime" "${args[@]}"
  else
    "$BENCH_SIMEE" golden ensure "$type" "$runtime"
  fi
}
template_plain=""
template_slim=""
for p in "${profile_list[@]}"; do
  recipe=$(arm_spec "$p" | cut -d' ' -f1)
  if [ "$recipe" = slim ] && [ -z "$template_slim" ]; then
    [ "$has_golden" = 1 ] || bench_die "the slim-golden arm needs a simee with \`golden\`"
    # The golden outlives no run of its own: it is never booted, only cloned (#1100), and swept at the end.
    template_slim=$(golden slim) || bench_die "simee golden ensure --profile slim '$type' $runtime failed"
    bench_log "slim golden $template_slim ($type, $runtime)"
  elif [ "$recipe" = plain ] && [ -z "$template_plain" ]; then
    if [ "$has_golden" = 1 ]; then
      template_plain=$(golden plain) || bench_die "simee golden ensure '$type' $runtime failed"
      bench_log "golden $template_plain ($type, $runtime)"
    else
      ios_create "${farm_prefix}template" "$type" "$runtime"
      template_plain=$IOS_UDID
      "$BENCH_SIMEE" boot "$template_plain" --settle --timeout 600 >&2 || bench_die "the template didn't boot"
      ios_shutdown "$template_plain" || bench_die "the template didn't shut down"
    fi
  fi
done
# --load: C settled clones in the background, then the burners; the host is recorded under it.
if [ -n "$BENCH_LOAD_BURN" ]; then
  load_template=${template_plain:-$template_slim}
  for ((i = 1; i <= load_clones; i++)); do
    u=$("$BENCH_SIMEE" clone "$load_template" "${farm_prefix}load-$i" 2>&1 | tail -1)
    case $u in *-*-*-*-*) ;; *) bench_die "simee clone $load_template ${farm_prefix}load-$i failed: $u" ;; esac
    bench_log "load clone $i of $load_clones: $u"
    "$BENCH_SIMEE" boot "$u" --settle --timeout 600 >&2 || bench_die "load clone $u didn't boot and settle"
  done
  bench_load_start "clones=$load_clones"
fi
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# sample_field ARM METRIC FIELD LINE: the field's value as a sample, when the line has a number for it.
sample_field() {
  local v
  v=$(field "$3" "$4")
  case $v in '' | -) ;; *) bench_sample "$1" "$2" "$v" ;; esac
}
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  order=()
  while read -r p; do order+=("$p"); done < <(arm_order "$BENCH_ROUND" "${profile_list[@]}")
  for p in "${order[@]}"; do
    read -r recipe boot_profile disables <<<"$(arm_spec "$p")"
    template=$template_plain
    [ "$recipe" = slim ] && template=$template_slim
    boot_args=""
    [ "$boot_profile" = - ] || boot_args=${boot_profile/=/ }
    labels=""
    [ "$disables" = 1 ] && labels=$stock_labels
    line=$(SIMEE="$BENCH_SIMEE" LABEL="r$BENCH_ROUND-$p" PREFIX="$farm_prefix" MODE=clone TEMPLATE="$template" \
      BOOT=many K="$k" BOOT_ARGS="$boot_args" DEVICE_TYPE="$type" RUNTIME="$runtime" DISABLE_LABELS="$labels" \
      MEM_INTERVAL_MS="$interval_ms" LATE_AFTER="$late" \
      "$BENCH_REPO/scripts/farm-bench-ios.sh" "$n" 2>"$BENCH_WORK/farm-$BENCH_ROUND-$p.err" | grep '^label=' | tail -1)
    if [ -z "$line" ]; then
      tail -3 "$BENCH_WORK/farm-$BENCH_ROUND-$p.err" >&2
      bench_sample "$p" "all settled, s" failed
      continue
    fi
    unsettled=$(field unsettled "$line")
    if [ "${unsettled:-1}" = 0 ]; then
      bench_sample "$p" "all settled, s" "$(field all_settled_s "$line")"
    else
      bench_sample "$p" "all settled, s" "$((n - unsettled))-of-$n"
    fi
    bench_sample "$p" "footprint per device, MB" "$(field fp_mb_per "$line")"
    sample_field "$p" "peak footprint per device until settled, MB" peak_mb_per "$line"
    sample_field "$p" "peak footprint of all devices until settled, MB" host_peak_mb "$line"
    sample_field "$p" "footprint per device at settle, MB" settled_mb_per "$line"
    sample_field "$p" "footprint per device 30 s after settle, MB" fp30_mb_per "$line"
    [ "$late" -gt 0 ] && sample_field "$p" "footprint per device $late s after settle, MB" late_mb_per "$line"
    bench_sample "$p" "processes per device" "$(field procs_per "$line")"
    bench_sample "$p" "devices' CPU 60 s after settling, % of a core" "$(field cpu_pct_idle60s "$line")"
  done
done
arms=$(
  IFS=,
  echo "${profile_list[*]}"
)
bench_finish "$arms" "$n clones of a booted-once $type ($runtime) golden per arm, simee boot-many -j $k; footprint per device is \`footprint\` (dirty, shared pages once) 60 s after settling; peak, at settle, +30 s and +${late} s are phys_footprint summed per device, sampled every $interval_ms ms by simee memory-watch; stock-cpu-plus disables $(grep -cvE '^[[:space:]]*(#|$)' "$stock_labels" 2>/dev/null || echo 0) labels from $(basename "$stock_labels") after boot; scripts/farm-bench-ios.sh MODE=clone BOOT=many.${BENCH_LOAD:+ Busy host on purpose (--load): $BENCH_LOAD, the clones booted and settled before the first arm.}"
