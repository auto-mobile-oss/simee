#!/usr/bin/env bash
# Android farm: clones of one settled golden AVD booted together, until every one is settled.
#
#   scripts/bench/android-farm.sh [--sizes "1 4 8"] [--k K] [--image DIR] [--emu EMU]
#                                 [--port N] [--prefix P] [--arm NAME[:K=V[,K=V...]]]...
#                                 [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# Creates a golden AVD (4 vCPUs, 2 GB), boots it once under emu until sys.boot_completed plus 60 s
# (so its simee disks are settled), stops it, then for each farm size and round runs
# scripts/farm-bench-android.sh, which clones the golden (`emu -clone-avd`, APFS copy-on-write),
# boots the clones K at a time (default: all at once), waits until each is settled (boot complete
# and the emu process under 60% of a core over the trailing 5 s), measures them idle and deletes them. The
# golden is deleted at the end. Per run: seconds until all were settled, failures, host memory
# used per device (system-wide vm_stat delta / N), and the median device's idle CPU and footprint.
# No stock comparison yet (docs/benchmarks.md, "Not yet measured").
#
# --arm NAME:K=V,...  (repeatable) an A/B arm: every emu of that arm starts with K=V in its
#   environment (e.g. `--arm default:SIMEE_EMU_QOS=default --arm farm:SIMEE_EMU_QOS=farm`).
#   Each round runs every arm at every size, the arm order rotating by round (arm 1 first in
#   round 1, arm 2 first in round 2, ...), so the host's drift falls on both. Samples are named
#   "NAME, N devices". Without --arm the run is one unnamed arm, as before ("N devices").
#   Added measures: median boot, s and median settle, s (each device from its own launch).
#   There is no foreground-responsiveness measure yet (not run: "Not yet measured").
# --prefix P  the AVD name prefix (default bench-farm-): the golden is P"golden-"<pid> and the
#   clones P<pid>-<i>. Lanes pass q21- so their AVDs are theirs.
# $BENCH_BOOT_PREFIX (a command and its arguments, e.g. `boot-slot.sh --`) gates each boot: it runs
#   as `$BENCH_BOOT_PREFIX true` before every emu start, so a host gate admits the boot. Boots are
#   then spaced by the gate, not simultaneous: use it for smoke runs, not for the published A/B.
# The quiet-host wait and the host record are bench_start's and bench_finish's, as in every
# scripts/bench script; summarize.py check judges the result file.
#
# Ports: device i gets console --port + 2(i-1) (default 5720); all must be free. Mind the host:
# --sizes 8 boots eight devices at once.
# Defaults: --sizes "1 4 8", --image system-images/android-36/google_apis/arm64-v8a.
# --quick: --sizes 1, one round.
# Reproduces docs/benchmarks.md "Android farm" (and docs/farm-android.md's benchmark).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
sizes=""
k=""
image=system-images/android-36/google_apis/arm64-v8a
port=5720
prefix=bench-farm-
arms=()
while [ $# -gt 0 ]; do
  case $1 in
    --sizes)
      sizes=$2
      shift 2
      ;;
    --k)
      k=$2
      shift 2
      ;;
    --image)
      image=$2
      shift 2
      ;;
    --emu)
      BENCH_EMU=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    --prefix)
      [ $# -ge 2 ] || bench_die "--prefix needs a name prefix"
      prefix=$2
      shift 2
      ;;
    --arm)
      [ $# -ge 2 ] || bench_die "--arm needs NAME or NAME:K=V[,K=V...]"
      arms+=("$2")
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
case $prefix in '' | *[!A-Za-z0-9._-]*) bench_die "--prefix takes letters, digits, . _ and -, not '$prefix'" ;; *) ;; esac
arm_names=()
arm_envs=()
for a in ${arms[@]+"${arms[@]}"}; do
  an=${a%%:*}
  ae=""
  case $a in *:*) ae=${a#*:} ;; *) ;; esac
  case $an in '' | *[!A-Za-z0-9._-]*) bench_die "--arm '$a': the name takes letters, digits, . _ and -" ;; *) ;; esac
  for seen in ${arm_names[@]+"${arm_names[@]}"}; do [ "$seen" = "$an" ] && bench_die "--arm $an given twice"; done
  # Each K=V becomes one word of EMU_ENV: NAME=VALUE with no spaces.
  ae=${ae//,/ }
  for kv in $ae; do
    case $kv in [A-Za-z_]*=*) ;; *) bench_die "--arm '$a': '$kv' is not NAME=VALUE" ;; esac
    case $kv in *[[:space:]]*) bench_die "--arm '$a': '$kv' has a space" ;; *) ;; esac
  done
  arm_names+=("$an")
  arm_envs+=("$ae")
done
if [ "${#arm_names[@]}" = 0 ]; then
  arm_names=("")
  arm_envs=("")
fi
[ "$BENCH_QUICK" = 1 ] && sizes=${sizes:-1}
sizes=${sizes:-1 4 8}
[ "$(uname -s)" = Darwin ] || bench_skip "scripts/farm-bench-android.sh uses macOS's vm_stat, footprint and top"
android_env
image_dir "$image"
max=0
for n in $sizes; do [ "$n" -gt "$max" ] && max=$n; done
for i in $(seq 0 $((max - 1))); do android_port $((port + 2 * i)); done
bench_start android-farm
emu_ready
golden="${prefix}golden-$$"
avd_create "$golden" "$IMAGE_DIR" -cores 4 -memory 2048
BENCH_ROUND=0
${BENCH_BOOT_PREFIX:-} true || bench_die "the boot gate refused the golden's boot (exit $?)"
android_boot emu "$golden" "$port" "$BENCH_WORK/golden.log" || bench_die "the golden AVD didn't boot; see $BENCH_WORK/golden.log"
bench_log "golden first boot ${BOOT_S}s; settling 60 s"
sleep 60
android_stop "$BOOT_PID" "$port"
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
na=${#arm_names[@]}
armnote=""
for ai in $(seq 0 $((na - 1))); do [ -z "${arm_names[ai]}" ] || armnote+="arm ${arm_names[ai]}: ${arm_envs[ai]:-no extra environment}. "; done
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for n in $sizes; do
    for off in $(seq 0 $((na - 1))); do
      # The arm order rotates by round: arm 1 first in round 1, arm 2 first in round 2, ...
      ai=$(((BENCH_ROUND - 1 + off) % na))
      arm=${arm_names[ai]}
      a="$n device$([ "$n" = 1 ] || echo s)"
      [ -z "$arm" ] || a="$arm, $a"
      extra=()
      [ -z "${arm_envs[ai]}" ] || extra+=("EMU_ENV=${arm_envs[ai]}")
      [ -z "${BENCH_BOOT_PREFIX:-}" ] || extra+=("BOOT_PREFIX=$BENCH_BOOT_PREFIX")
      line=$(env EMU="$BENCH_EMU" EMU_TOOL="$BENCH_EMU" BASE_PORT="$port" OUT="$BENCH_WORK/farm" PREFIX="$prefix$$-$BENCH_ROUND-${arm:+$arm-}$n-" ${k:+K=$k} ANDROID_HOME="$BENCH_SDK" \
        ${extra[@]+"${extra[@]}"} \
        "$BENCH_REPO/scripts/farm-bench-android.sh" "bench-$$-$BENCH_ROUND-${arm:+$arm-}$n" "$golden" "$n" 2>"$BENCH_WORK/farm-$BENCH_ROUND-${arm:+$arm-}$n.err" | grep '^label=' | tail -1)
      if [ -z "$line" ]; then
        bench_sample "$a" "all settled, s" failed
        tail -3 "$BENCH_WORK/farm-$BENCH_ROUND-${arm:+$arm-}$n.err" >&2
        continue
      fi
      bench_sample "$a" "all settled, s" "$(field all_settled_s "$line")"
      bench_sample "$a" "median boot, s" "$(field boot_med_s "$line")"
      bench_sample "$a" "median settle, s" "$(field settle_med_s "$line")"
      bench_sample "$a" "failures" "$(field failures "$line")"
      bench_sample "$a" "host memory used per device, MB" "$(awk -v s="$(field sys_mb "$line")" -v n="$n" 'BEGIN { printf "%d", s / n }')"
      bench_sample "$a" "idle host CPU per device, % of a core (median device)" "$(field idle_cpu_pct_med "$line")"
      bench_sample "$a" "footprint per device, MB (median device)" "$(field footprint_mb_med "$line")"
    done
  done
done
armlist=""
for an in ${arm_names[@]+"${arm_names[@]}"}; do [ -z "$an" ] || armlist+="${armlist:+,}$an"; done
bench_finish "$armlist" "${armnote}Clones of a settled golden ($IMAGE_DIR, 4 vCPUs, 2 GB, created ${AVD_MODE:-fresh} and booted here); scripts/farm-bench-android.sh MODE=clone${k:+ with K=$k}."
