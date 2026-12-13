#!/usr/bin/env bash
# Low-disk build mode for small VMs (#1769): Hive and Claude cloud workers have about 10 GB of disk
# and 3.8 GiB of RAM, which scripts/check.sh's several targets in one target/ do not fit.
#
#   scripts/low-disk.sh run [--record] -- scripts/check.sh   # run a command in the mode
#   eval "$(scripts/low-disk.sh env)"                          # the mode in this shell
#   scripts/low-disk.sh active                                 # exit 0 when the mode applies
#   scripts/low-disk.sh prune                                  # delete every incremental/ dir
#   scripts/low-disk.sh preflight [NEED_GB]                    # stop early when disk is short
#
# The mode applies when SIMEE_LOW_DISK=1, or when the target dir's filesystem has less free disk than
# SIMEE_LOW_DISK_THRESHOLD_GB (default 15), on Linux only: on any other host (a Mac) the mode is
# opt-in with SIMEE_LOW_DISK=1, since it deletes incremental output and drops debuginfo.
# SIMEE_LOW_DISK=0 turns it off. It sets
# CARGO_INCREMENTAL=0, CARGO_PROFILE_DEV_DEBUG=0 and CARGO_BUILD_JOBS (one job per 1.5 GiB of RAM,
# at most the CPU count; left unset when the RAM is unknown), each only when you haven't set it. `run` deletes target/*/incremental
# and target/<triple>/*/incremental before the command, prints the free disk before and after, and
# with --record writes the peak disk use to target/.simee-disk-need, which `preflight` reads when
# given no NEED_GB. Test overrides: SIMEE_LOW_DISK_FREE_KB, SIMEE_LOW_DISK_MEM_KB, SIMEE_LOW_DISK_CPUS, SIMEE_LOW_DISK_OS.
set -uo pipefail

target=${CARGO_TARGET_DIR:-target}
need_file=$target/.simee-disk-need

die() {
  echo "low-disk: $*" >&2
  exit 2
}

free_kb() {
  if [[ -n ${SIMEE_LOW_DISK_FREE_KB:-} ]]; then
    echo "$SIMEE_LOW_DISK_FREE_KB"
    return
  fi
  local dir=$target
  [[ -d $dir ]] || dir=.
  df -Pk "$dir" | awk 'NR == 2 { print $4 }'
}

mem_kb() {
  if [[ -n ${SIMEE_LOW_DISK_MEM_KB+set} ]]; then
    echo "$SIMEE_LOW_DISK_MEM_KB"
  elif [[ -r /proc/meminfo ]]; then
    awk '/^MemTotal:/ { print $2 }' /proc/meminfo
  elif bytes=$(sysctl -n hw.memsize 2>/dev/null) && [[ -n $bytes ]]; then
    echo $((bytes / 1024))
  fi
}

cpus() {
  echo "${SIMEE_LOW_DISK_CPUS:-$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 1)}"
}

gb() { awk -v k="$1" 'BEGIN { printf "%.1f", k / 1048576 }'; }

active() {
  case ${SIMEE_LOW_DISK:-} in
    1) return 0 ;;
    0) return 1 ;;
    *) ;;
  esac
  local free threshold
  # Automatic mode is for Linux VMs; a Mac opts in with SIMEE_LOW_DISK=1.
  [[ ${SIMEE_LOW_DISK_OS:-$(uname -s)} == Linux ]] || return 1
  free=$(free_kb)
  [[ -n $free ]] || return 1
  threshold=${SIMEE_LOW_DISK_THRESHOLD_GB:-15}
  [[ $free -lt $((threshold * 1048576)) ]]
}

# One cargo job per 1.5 GiB of RAM, between 1 and the CPU count.
jobs_for() {
  local mem n
  mem=$(mem_kb)
  n=$(cpus)
  [[ -n $mem ]] || return 0
  local j=$((mem * 2 / 3145728))
  ((j < 1)) && j=1
  ((j > n)) && j=$n
  echo "$j"
}

# Print `NAME=value` for each variable the mode sets and the caller hasn't.
settings() {
  [[ -n ${CARGO_INCREMENTAL:-} ]] || echo "CARGO_INCREMENTAL=0"
  [[ -n ${CARGO_PROFILE_DEV_DEBUG:-} ]] || echo "CARGO_PROFILE_DEV_DEBUG=0"
  local j
  [[ -n ${CARGO_BUILD_JOBS:-} ]] || { j=$(jobs_for) && [[ -n $j ]] && echo "CARGO_BUILD_JOBS=$j"; }
  return 0
}

prune() {
  local d n=0
  [[ -d $target ]] || return 0
  for d in "$target"/*/incremental "$target"/*/*/incremental; do
    [[ -d $d ]] || continue
    rm -rf "$d"
    n=$((n + 1))
  done
  echo "low-disk: removed $n incremental dir(s) under $target"
}

report() { echo "low-disk: $1: $(gb "$(free_kb)") GB free"; }

cmd=${1:-}
[[ -n $cmd ]] && shift
case $cmd in
  active) active ;;
  env)
    active || exit 0
    settings | sed 's/^/export /'
    ;;
  prune) prune ;;
  preflight)
    need=${1:-}
    if [[ -z $need && -f $need_file ]]; then
      need_kb=$(cat "$need_file")
    elif [[ -n $need ]]; then
      [[ $need =~ ^[0-9]+$ ]] || die "NEED_GB must be a whole number, got '$need'"
      need_kb=$((need * 1048576))
    else
      echo "low-disk: no recorded need ($need_file); pass NEED_GB or run with --record once"
      exit 0
    fi
    free=$(free_kb)
    if [[ $free -lt $need_kb ]]; then
      echo "low-disk: need $(gb "$need_kb") GB free, have $(gb "$free") GB. Run scripts/low-disk.sh prune, delete target/ (or the directories you don't need) and retry." >&2
      exit 1
    fi
    echo "low-disk: preflight ok ($(gb "$free") GB free, need $(gb "$need_kb") GB)"
    ;;
  run)
    record=0
    if [[ ${1:-} == --record ]]; then
      record=1
      shift
    fi
    [[ ${1:-} == -- ]] && shift
    [[ $# -gt 0 ]] || die "run needs a command after --"
    if active; then
      while IFS= read -r kv; do
        [[ -n $kv ]] && export "${kv?}"
      done < <(settings)
      echo "low-disk: on (CARGO_INCREMENTAL=$CARGO_INCREMENTAL CARGO_PROFILE_DEV_DEBUG=$CARGO_PROFILE_DEV_DEBUG CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-unset})"
      prune
    else
      echo "low-disk: off"
    fi
    start_free=$(free_kb)
    report start
    # Sample free disk while the command runs to find the peak use.
    min_file=$(mktemp "${TMPDIR:-/tmp}/low-disk.XXXXXX")
    # Only this shell removes it: the sampler below inherits the trap and a quick kill runs it there.
    trap '[[ $BASHPID -eq $$ ]] && rm -f "$min_file"' EXIT
    echo "$start_free" >"$min_file"
    (
      while sleep 2; do
        f=$(free_kb)
        [[ $f -lt $(cat "$min_file") ]] && echo "$f" >"$min_file"
      done
    ) &
    sampler=$!
    "$@"
    status=$?
    kill "$sampler" 2>/dev/null
    wait "$sampler" 2>/dev/null
    end_free=$(free_kb)
    [[ $end_free -lt $(cat "$min_file") ]] && echo "$end_free" >"$min_file"
    peak=$((start_free - $(cat "$min_file")))
    ((peak < 0)) && peak=0
    report end
    echo "low-disk: peak use $(gb "$peak") GB during the command"
    if [[ $record == 1 && $status == 0 ]]; then
      mkdir -p "$target" && echo "$peak" >"$need_file"
    fi
    exit "$status"
    ;;
  *) die "usage: low-disk.sh run [--record] -- CMD | env | active | prune | preflight [NEED_GB]" ;;
esac
