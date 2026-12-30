# shellcheck shell=bash disable=SC2034
# (SC2034: the variables set here are read by the scripts that source it.)
# What every scripts/bench/*.sh shares; sourced, never run. Works on macOS's bash 3.2 (no
# associative arrays) and on Linux.
#
# Conventions (docs/benchmarks.md, "Reproducing a number"):
# - `--help` prints the script's header comment; `--rounds N` (default 3) rounds, medians;
#   `--quick` one short round (a smoke test, not a number to publish); `--out DIR` for results
#   (default bench/results, which git ignores).
# - The host is quiet before anything is measured (quiet.sh: load, foreign emulators, simulators and
#   compilers, thermal pressure, battery power; a bounded wait, then a refusal that lists what is
#   busy, exit status 4). `--no-quiet-gate` skips it, for a smoke run whose numbers aren't
#   published. docs/research/bench-protocol.md.
# - `--load T` measures on a busy host on purpose: the gate is skipped, T CPU burners (one `yes`
#   each, a core apiece) run from the start of the measuring to the end, and the host record carries
#   the load (`load`: burners and whatever background the script adds, such as ios-farm.sh's
#   --load-clones) beside memory pressure, compressor and swap at the start and the end. A --load
#   result is never publishable: summarize.py check refuses it for docs/benchmarks.md; it goes in
#   docs/benchmarks-pending.md as a busy-host reading.
# - The host is recorded at the start and the end (model, chip, cores, memory, OS, load average,
#   thermal state, power source, simee's commit): scripts/bench/summarize.py host; bench_finish
#   writes it as <name>-<time>.host.json beside the results, with the spread of every measure.
# - Every device a run uses it creates itself and deletes on exit (AVDs with `emu -delete-avd`,
#   simulators with `simctl delete`, by UDID), or, where a script says so (camera.sh), it is a
#   booted device named on the command line, which the run leaves as it found it. It never touches
#   another device, nor ever one on the protected list (bench_refuse_protected), never quits
#   Simulator.app, never runs `adb kill-server`, and stops only the PIDs it started (SIGINT first).
# - Samples go through bench_sample; bench_finish writes the JSON and prints a Markdown table.

# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1

BENCH_REPO=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
BENCH_DIR="$BENCH_REPO/scripts/bench"
BENCH_ROUNDS=3
BENCH_QUICK=0
BENCH_OUT=${BENCH_OUT:-$BENCH_REPO/bench/results}
BENCH_ROUND=0
# 1: the rounds' medians must also lie within the noise budget of each other (summarize.py's
# --round-range). For a benchmark that times one command many times in each round.
BENCH_ROUND_RANGE=0
# A glob over metrics given as a range, for every arm, when one arm's is noisy (--or-range).
BENCH_OR_RANGE=""
# The result file once bench_checkpoint has named it; bench_finish writes there.
BENCH_RESULT=""
BENCH_ARGS="$*"
BENCH_PIDS=()
# Devices the run measures but did not boot (UDIDs, AVD names, emulator-PORT serials): the gate
# doesn't count them as foreign. Set with bench_target before bench_start.
BENCH_TARGETS=()
BENCH_CLEANUP=()
BENCH_SHIFT=1
BENCH_QUIET_GATE=${BENCH_QUIET_GATE:-1}
# --load T: the burner count (empty: a quiet-host run). BENCH_LOAD_DEFER=1: the script starts the
# load itself (bench_load_start) once its own background is up, not bench_start.
BENCH_LOAD_BURN=""
BENCH_LOAD_DEFER=${BENCH_LOAD_DEFER:-0}
# The load as JSON once bench_load_start has run; summarize.py writes it into the host record.
BENCH_LOAD=""
# bench_start sets it ("passed", "passed after 12 s", "disabled"); summarize.py reads it.
BENCH_GATE_STATUS=""
BENCH_SCRIPT=$0
export BENCH_GATE_STATUS BENCH_SCRIPT
# shellcheck source=quiet.sh
. "$BENCH_DIR/quiet.sh"
# shellcheck source=renderer-log.sh
. "$BENCH_DIR/renderer-log.sh"

# Devices no benchmark touches, whatever it is told: the owner's and CI's own (emulators by serial,
# simulators by UDID). $BENCH_PROTECTED_DEVICES (space-separated) adds to them, never replaces them.
BENCH_PROTECTED_BUILTIN="emulator-5554 emulator-5556 emulator-5558 emulator-5590 emulator-5680 8B529975-BB5F-4ED5-8309-0FF04764BAE6"

# Exits (status 2) when any device named is protected. UDIDs compare in any case.
bench_refuse_protected() {
  local d p
  for d in "$@"; do
    for p in $BENCH_PROTECTED_BUILTIN ${BENCH_PROTECTED_DEVICES:-}; do
      [ "$(printf %s "$d" | tr '[:lower:]' '[:upper:]')" = "$(printf %s "$p" | tr '[:lower:]' '[:upper:]')" ] &&
        bench_die "$d is a protected device (built in, or in BENCH_PROTECTED_DEVICES); not touching it"
    done
  done
  return 0
}

# bench_refuse_protected_port PORT: exits (status 2) unless PORT is an even number whose console
# serial (emulator-PORT) and adb port's (emulator-PORT+1: the adb port is the next one up, and the
# console that owns that number would collide with it) are both unprotected. It looks at the
# number only, so a protected port is refused whether or not its device is up.
bench_refuse_protected_port() {
  local port=$1
  case $port in '' | *[!0-9]*) bench_die "port '$port' is not a number" ;; *) ;; esac
  { [ "${#port}" -le 5 ] && [ $((10#$port)) -le 65534 ]; } || bench_die "port $port is out of range"
  port=$((10#$port))
  [ $((port % 2)) = 0 ] || bench_die "port $port is odd: a console port is even (its adb port is the next one up)"
  bench_refuse_protected "emulator-$port" "emulator-$((port + 1))"
}

bench_help() {
  awk 'NR == 1 { next } /^#/ { sub(/^# ?/, ""); print; next } { exit }' "$0"
  echo
  echo "Every benchmark waits for a quiet host first (scripts/bench/quiet.sh, docs/research/bench-protocol.md)"
  echo "and refuses, exit status 4, when it stays busy. --no-quiet-gate skips the gate: a smoke run whose"
  echo "numbers are not published. --load T skips it on purpose and runs T CPU burners: a busy-host"
  echo "reading, never publishable in docs/benchmarks.md (docs/benchmarks-pending.md takes it, labeled)."
}

bench_die() {
  echo "$(basename "$0"): $*" >&2
  exit 2
}
bench_log() { echo "[$(date +%H:%M:%S)] $*" >&2; }

# Options every benchmark takes. Call from the script's option loop with "$@"; on success it sets
# BENCH_SHIFT to the number of arguments it consumed.
bench_opt() {
  BENCH_SHIFT=1
  case $1 in
    -h | --help)
      bench_help
      exit 0
      ;;
    --rounds)
      [ $# -ge 2 ] || bench_die "--rounds needs a number"
      BENCH_ROUNDS=$2
      BENCH_SHIFT=2
      ;;
    --quick)
      BENCH_QUICK=1
      BENCH_ROUNDS=1
      ;;
    --out)
      [ $# -ge 2 ] || bench_die "--out needs a directory"
      BENCH_OUT=$2
      BENCH_SHIFT=2
      ;;
    --no-quiet-gate) BENCH_QUIET_GATE=0 ;;
    --load)
      [ $# -ge 2 ] || bench_die "--load needs a burner count (0 for none)"
      case $2 in '' | *[!0-9]*) bench_die "--load $2: a burner count, 0 or more" ;; *) ;; esac
      BENCH_LOAD_BURN=$((10#$2))
      BENCH_SHIFT=2
      ;;
    *) bench_die "unknown option $1 (--help lists them)" ;;
  esac
}

# Exit status 3: this host can't run the benchmark (run-all.sh reports it as skipped).
bench_skip() {
  echo "$(basename "$0"): skipped: $*" >&2
  exit 3
}

now() { perl -MTime::HiRes=time -e 'printf "%.3f\n", time'; }
since() { awk -v a="$(now)" -v b="$1" -v d="${2:-2}" 'BEGIN { printf "%.*f\n", d, a - b }'; }
load1() {
  if [ -r /proc/loadavg ]; then cut -d' ' -f1 /proc/loadavg; else sysctl -n vm.loadavg | awk '{print $2}'; fi
}
ncpu() { getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu; }
median() {
  grep -E '^-?[0-9.]+$' | sort -n | awk '{ v[NR] = $1 } END { if (NR % 2) print v[(NR + 1) / 2]; else if (NR) printf "%.3f\n", (v[NR / 2] + v[NR / 2 + 1]) / 2 }'
}

# hyperfine_median_ms FILE DIGITS: the median run of the one command in hyperfine's JSON export, in ms.
# hyperfine 2 lists each run in `measurements`, in place of 1's `times`.
hyperfine_median_ms() {
  python3 -I -c '
import json, statistics, sys
r = json.load(open(sys.argv[1]))["results"][0]
times = r.get("times") or [m["time_wall_clock"]["value"] for m in r["measurements"]]
print("%.*f" % (int(sys.argv[2]), statistics.median(times) * 1000))
' "$1" "$2"
}

# bench_target ID...: devices this run measures that were already running.
bench_target() { BENCH_TARGETS+=("$@"); }

# bench_gate: waits for a quiet host (quiet.sh) and sets BENCH_GATE_STATUS, or refuses with what is
# busy and exits 4 (run-all.sh stops the run on it: the next benchmark would wait for the same busy
# host). Processes this run tracks are its own, not foreign (BENCH_PIDS entries: a PID, or
# "PID|lstart|command", one per line to quiet.sh), and so are the devices it measures that the user
# booted (bench_target). BENCH_QUIET_GATE=0 (--no-quiet-gate) skips the gate.
bench_gate() {
  if [ -n "$BENCH_LOAD_BURN" ]; then
    BENCH_GATE_STATUS="disabled (--load: a busy host on purpose)"
    bench_log "--load: the quiet gate is skipped on purpose; this run's numbers are busy-host readings"
    return 0
  fi
  if [ "$BENCH_QUIET_GATE" = 0 ]; then
    BENCH_GATE_STATUS="disabled (--no-quiet-gate)"
    return 0
  fi
  bench_log "waiting for a quiet host (up to ${BENCH_QUIET_WAIT:-300} s)"
  local allow=""
  [ ${#BENCH_PIDS[@]} -gt 0 ] && allow=$(printf '%s\n' "${BENCH_PIDS[@]}")
  BENCH_GATE_STATUS=$(BENCH_QUIET_WHO=$(basename "$0") BENCH_QUIET_ALLOW_PIDS="$allow" BENCH_QUIET_TARGETS="${BENCH_TARGETS[*]:-}" quiet_gate) || exit 4
  bench_log "host is quiet: $BENCH_GATE_STATUS"
}

# Starts the run: the quiet gate, a work directory, the samples file, the host at the start, the
# exit trap.
bench_start() {
  BENCH_NAME=$1
  bench_gate
  BENCH_WORK=$(mktemp -d "${TMPDIR:-/tmp}/bench-$BENCH_NAME.XXXXXX")
  BENCH_SAMPLES="$BENCH_WORK/samples.tsv"
  : >"$BENCH_SAMPLES"
  mkdir -p "$BENCH_OUT"
  python3 -I "$BENCH_DIR/summarize.py" host >"$BENCH_WORK/host-start.json"
  trap bench_cleanup EXIT
  trap 'exit 130' INT TERM
  bench_log "$BENCH_NAME: rounds=$BENCH_ROUNDS quick=$BENCH_QUICK work=$BENCH_WORK"
  [ -n "$BENCH_LOAD_BURN" ] && [ "$BENCH_LOAD_DEFER" != 1 ] && bench_load_start ""
  return 0
}

# bench_load_json BURN [KEY=N...]: the load as one JSON object: {"burn_threads": BURN, KEY: N...}.
# Values are whole numbers; anything else is refused (status 1).
bench_load_json() {
  local out kv k v
  case $1 in '' | *[!0-9]*) return 1 ;; *) ;; esac
  out="{\"burn_threads\": $((10#$1))"
  shift
  for kv in "$@"; do
    k=${kv%%=*}
    v=${kv#*=}
    case $k in '' | *[!a-z0-9_]*) return 1 ;; *) ;; esac
    case $kv in *=*) ;; *) return 1 ;; esac
    case $v in '' | *[!0-9]*) return 1 ;; *) ;; esac
    out="$out, \"$k\": $((10#$v))"
  done
  printf '%s}\n' "$out"
}

# bench_burn_start N: N CPU burners (one `yes` each, a core apiece), tracked and in BENCH_BURNERS,
# and a wait: they reach the 1-minute load slowly. bench_burn_stop stops them; so does the exit.
BENCH_BURNERS=()
bench_burn_start() {
  local i
  for ((i = 0; i < $1; i++)); do
    # A non-interactive shell starts a background job with SIGINT ignored, and bench_stop_pid's
    # SIGINT would then wait out its grace on each burner: put SIGINT back first. Not with bash's
    # `trap - INT`, which can't undo a SIGINT ignored when this script started (run in the
    # background, as script-tests.sh runs its tests): python resets it, then becomes `yes`.
    python3 -I -c 'import os, signal
signal.signal(signal.SIGINT, signal.SIG_DFL)
os.execvp("yes", ["yes"])' >/dev/null &
    BENCH_BURNERS+=("$!")
    bench_track $! yes
  done
  [ "$1" -gt 0 ] && sleep "${BENCH_LOAD_RAMP:-30}"
  return 0
}
bench_burn_stop() {
  local p
  for p in ${BENCH_BURNERS[@]+"${BENCH_BURNERS[@]}"}; do bench_stop_pid "$p" 5; done
  BENCH_BURNERS=()
}

# bench_load_start [KEY=N...]: (empty arguments are skipped) with --load, starts its burners (tracked; stopped on exit), records
# the load (BENCH_LOAD, with the script's own background as KEY=N, e.g. clones=2) and takes the
# host record's start again, so it reads the host under the load the run measures in. Without
# --load, nothing.
bench_load_start() {
  local i
  [ -n "$BENCH_LOAD_BURN" ] || return 0
  local pairs=()
  for i in "$@"; do [ -z "$i" ] || pairs+=("$i"); done
  BENCH_LOAD=$(bench_load_json "$BENCH_LOAD_BURN" ${pairs[@]+"${pairs[@]}"}) || bench_die "bad load description: $*"
  export BENCH_LOAD
  bench_burn_start "$BENCH_LOAD_BURN"
  python3 -I "$BENCH_DIR/summarize.py" host >"$BENCH_WORK/host-start.json"
  bench_log "busy host on purpose: $BENCH_LOAD, 1-minute load $(load1)"
}

# bench_sample ARM METRIC VALUE: one measurement of round $BENCH_ROUND.
bench_sample() {
  printf '%s\t%s\t%s\t%s\t%s\n' "$BENCH_ROUND" "$1" "$2" "$3" "$(load1)" >>"$BENCH_SAMPLES"
  bench_log "round $BENCH_ROUND $1 $2=$3"
}

# bench_renderer ARM LOG: records the renderer the boot that wrote LOG ran (log_renderer) under
# ARM's column. bench_finish puts them in the result (`renderers`).
bench_renderer() {
  local r
  r=$(log_renderer "$2")
  printf '%s\t%s\n' "$1" "$r" >>"$BENCH_WORK/renderers.tsv"
  bench_log "round $BENCH_ROUND $1 renderer: $r"
}

# Writes bench/results/<name>-<time>.json and prints the table. Optional: the arms' column order
# (comma-separated) and a note printed under the table.
bench_finish() {
  python3 -I "$BENCH_DIR/summarize.py" host >"$BENCH_WORK/host-end.json"
  local out
  out=${BENCH_RESULT:-$BENCH_OUT/$BENCH_NAME-$(date +%Y%m%d-%H%M%S).json}
  local gfx_args=()
  [ -s "$BENCH_WORK/renderers.tsv" ] && gfx_args=(--renderers "$BENCH_WORK/renderers.tsv")
  python3 -I "$BENCH_DIR/summarize.py" finish --name "$BENCH_NAME" --samples "$BENCH_SAMPLES" \
    ${gfx_args[@]+"${gfx_args[@]}"} --host-start "$BENCH_WORK/host-start.json" --host-end "$BENCH_WORK/host-end.json" --out "$out" \
    --args "$BENCH_ARGS" --arms "${1:-}" --note "${2:-}" --round-range "$BENCH_ROUND_RANGE" \
    --or-range "$BENCH_OR_RANGE"
}

# bench_checkpoint [ARMS [NOTE]]: writes the result of the rounds finished so far, to the file
# bench_finish later overwrites (BENCH_RESULT). A run cut off by a job timeout or a cancel keeps
# its finished rounds, and summarize.py check judges them like any result: 3 rounds or more, or it
# says why not. Call it between rounds, never inside one, so a half-measured round is never in it.
# Prints the table, as bench_finish does.
bench_checkpoint() {
  [ -n "${BENCH_RESULT:-}" ] || BENCH_RESULT="$BENCH_OUT/$BENCH_NAME-$(date +%Y%m%d-%H%M%S).json"
  bench_finish "${1:-}" "${2:-}"
}

# bench_budget_allows BUDGET_MIN ELAPSED_S LONGEST_S DONE: whether another round may start. No budget
# (0) allows it; so does a run with no finished round (the first always runs); otherwise the time
# used plus the longest round so far must fit in the budget.
bench_budget_allows() {
  [ "$1" -gt 0 ] && [ "$4" -gt 0 ] || return 0
  [ $(($2 + $3)) -le $(($1 * 60)) ]
}

# bench_round_start: called before each round; status 1 when BENCH_DEADLINE (seconds since the epoch;
# unset: none) is too close for one more, so the caller stops and finishes with the rounds it has. A
# round is taken to need a quarter more than the longest so far, or BENCH_ROUND_ESTIMATE seconds
# before the first, plus a minute to write the result and delete the devices.
# bench_round_end: called after each round.
BENCH_ROUND_LONGEST=0
BENCH_ROUND_T0=0
bench_round_start() {
  local need=${BENCH_ROUND_ESTIMATE:-0} left
  BENCH_ROUND_T0=$SECONDS
  [ -n "${BENCH_DEADLINE:-}" ] || return 0
  [ "$BENCH_ROUND_LONGEST" -gt 0 ] && need=$((BENCH_ROUND_LONGEST * 5 / 4))
  left=$((BENCH_DEADLINE - $(date +%s)))
  [ "$left" -ge $((need + 60)) ] && return 0
  bench_log "round $BENCH_ROUND not started: it needs about $need s, and the deadline is in $left s"
  return 1
}
bench_round_end() {
  local took=$((SECONDS - BENCH_ROUND_T0))
  [ "$took" -gt "$BENCH_ROUND_LONGEST" ] && BENCH_ROUND_LONGEST=$took
  return 0
}

# with_timeout CMD...: CMD, killed after BENCH_CALL_TIMEOUT s (60). A hung call otherwise holds a
# run until the job's own timeout (a matrix cell lost 3.5 hours to one simee screenshot, 2026-12-06).
with_timeout() { timeout -k 5 "${BENCH_CALL_TIMEOUT:-60}" "$@"; }
# boot_adb ARGS: adb while a device starts or stops, killed after BOOT_CALL_TIMEOUT s (30). A device can stop answering
# with adb still listing it: one such getprop never returned, and BOOT_TIMEOUT was never looked at (2026-12-29).
boot_adb() { BENCH_CALL_TIMEOUT=${BOOT_CALL_TIMEOUT:-30} with_timeout "$BENCH_ADB" "$@"; }

# bench_jank LOG SERIAL [PID]: scripts/android-jank.sh's key=value line on stdout. Its stderr goes to
# LOG, and a run that failed or timed out (BENCH_CALL_TIMEOUT) prints nothing and returns its
# status, so the exit status survives and a caller never reads a failure as 0 (#3285).
bench_jank() {
  local log=$1 out
  shift
  out=$(ANDROID_HOME=$BENCH_SDK with_timeout "$BENCH_REPO/scripts/android-jank.sh" "$@" 2>>"$log") || return $?
  printf '%s\n' "$out" | tail -1
}
# jank_field NAME LINE: the value of NAME in a bench_jank line; `failed` where the line is empty or
# lacks the field, so summarize.py leaves the round out of the median instead of counting a 0.
jank_field() {
  local v
  v=$(printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p")
  echo "${v:-failed}"
}

# Cleanup runs in reverse order of registration, after every tracked PID has stopped.
bench_on_exit() { BENCH_CLEANUP+=("$*"); }

# A PID alone is not an identity: hours into a run macOS can hand a finished process's PID to an
# unrelated one. A process this run started is its PID and its start time (ps lstart, which an
# exec doesn't change) and, where the caller gives the command it will run and it was seen, that
# command. A tracked PID is signaled only while all of these still match. BENCH_PIDS holds the entries,
# "PID|lstart|command" (command empty when none was recorded); an identity is the part after the
# PID, "lstart|command".
bench_pid_start() { ps -o lstart= -p "$1" 2>/dev/null | sed 's/^ *//; s/ *$//'; }
bench_pid_cmd() { ps -o command= -p "$1" 2>/dev/null | sed 's/^ *//; s/ *$//'; }
# bench_pid_is PID IDENTITY: PID is still the process IDENTITY ("lstart|command") describes.
bench_pid_is() {
  local want_start=${2%%|*} want_cmd=${2#*|}
  [ -n "$1" ] && [ -n "$want_start" ] && [ "$(bench_pid_start "$1")" = "$want_start" ] || return 1
  [ -z "$want_cmd" ] || [ "$(bench_pid_cmd "$1")" = "$want_cmd" ]
}
# bench_track PID [COMMAND]: records PID's start time now, at launch, and tracks it at once (an
# interrupt from here on still stops it). With COMMAND (a path), it then adds the command line
# once the process has exec'd it (a launch is a fork, then exec's, and the command shows the
# launching shell's until then), polled for BENCH_TRACK_WAIT/10 s (5 s). A command that was never
# seen is not recorded at all: the entry keeps the start time alone, which still identifies the
# process, where the launcher's command would fail every later check on the real one. A process
# already gone is recorded with no start time, so it is never signaled.
bench_track() {
  local pid=$1 expect=${2:-} start cmd i e keep=()
  start=$(bench_pid_start "$pid")
  BENCH_PIDS+=("$pid|$start|")
  [ -n "$expect" ] && [ -n "$start" ] || return 0
  for i in $(seq 1 "${BENCH_TRACK_WAIT:-50}"); do
    cmd=$(bench_pid_cmd "$pid")
    case $cmd in
      "$expect"*)
        for e in "${BENCH_PIDS[@]}"; do
          if [ "$e" = "$pid|$start|" ]; then keep+=("$pid|$start|$cmd"); else keep+=("$e"); fi
        done
        BENCH_PIDS=("${keep[@]}")
        return 0
        ;;
      *) ;;
    esac
    sleep 0.1
  done
  return 0
}
# bench_identity PID: the identity recorded for a tracked PID ("lstart|command"); status 1 when
# PID isn't tracked.
bench_identity() {
  local e
  for e in ${BENCH_PIDS[@]+"${BENCH_PIDS[@]}"}; do
    [ "${e%%|*}" = "$1" ] && {
      printf '%s\n' "${e#*|}"
      return 0
    }
  done
  return 1
}
bench_untrack() {
  local keep=() p
  for p in ${BENCH_PIDS[@]+"${BENCH_PIDS[@]}"}; do [ "${p%%|*}" = "$1" ] || keep+=("$p"); done
  BENCH_PIDS=(${keep[@]+"${keep[@]}"})
}
# bench_pid_live PID [IDENTITY]: PID is running and, when it has a tracked IDENTITY, is that process.
bench_pid_live() { if [ -n "${2:-}" ]; then bench_pid_is "$1" "$2"; else kill -0 "$1" 2>/dev/null; fi; }
# Stops a PID this run started: SIGINT, then SIGTERM after $2 s (30), then waits. A PID with an
# identity (the one bench_track recorded, or $3, an IDENTITY of the caller's own) that is no longer
# the process that was started (it exited and the number was reused) is dropped and never
# signaled; a PID with none is signaled as before.
bench_stop_pid() {
  local pid=$1 grace=${2:-30} i ident=${3:-}
  [ -n "$ident" ] || ! bench_identity "$pid" >/dev/null || ident=$(bench_identity "$pid")
  bench_pid_live "$pid" "$ident" || {
    bench_untrack "$pid"
    return 0
  }
  kill -INT "$pid" 2>/dev/null
  for i in $(seq 1 $((grace * 10))); do
    bench_pid_live "$pid" "$ident" || break
    sleep 0.1
  done
  if bench_pid_live "$pid" "$ident"; then
    kill -TERM "$pid" 2>/dev/null
    for i in $(seq 1 100); do
      bench_pid_live "$pid" "$ident" || break
      sleep 0.1
    done
  fi
  wait "$pid" 2>/dev/null
  bench_untrack "$pid"
}
bench_cleanup() {
  local rc=$? p i
  trap - EXIT INT TERM
  for p in ${BENCH_PIDS[@]+"${BENCH_PIDS[@]}"}; do bench_stop_pid "${p%%|*}"; done
  for ((i = ${#BENCH_CLEANUP[@]} - 1; i >= 0; i--)); do eval "${BENCH_CLEANUP[i]}" || true; done
  [ -n "${BENCH_KEEP_WORK:-}" ] || rm -rf "${BENCH_WORK:-/nonexistent}"
  exit "$rc"
}

# CPU-seconds (user + system) a process and its descendants have used.
tree_pids() {
  local p c
  for p in "$@"; do
    echo "$p"
    for c in $(pgrep -P "$p" 2>/dev/null); do tree_pids "$c"; done
  done
}
cpu_s() {
  local pids
  pids=$(tree_pids "$@")
  if [ -r /proc/self/stat ]; then
    local tck
    tck=$(getconf CLK_TCK)
    for p in $pids; do [ -r "/proc/$p/stat" ] && sed 's/^.*) //' "/proc/$p/stat"; done |
      awk -v t="$tck" '{ s += $12 + $13 } END { printf "%.2f\n", s / t }'
  else
    # shellcheck disable=SC2046,SC2086
    ps -o time= $(printf -- '-p %s ' $pids) 2>/dev/null |
      awk '{ n = split($1, a, /[-:]/); s = 0; for (i = 1; i <= n; i++) s = s * 60 + a[i]; t += s } END { printf "%.2f\n", t }'
  fi
}
# Resident memory of a process and its descendants, MB.
rss_mb() {
  local pids
  pids=$(tree_pids "$@")
  # shellcheck disable=SC2046,SC2086
  ps -o rss= $(printf -- '-p %s ' $pids) 2>/dev/null | awk '{ s += $1 } END { printf "%d\n", s / 1024 }'
}

# --- Android -----------------------------------------------------------------------------------

android_env() {
  if [ -z "${ANDROID_HOME:-}" ]; then
    if [ "$(uname -s)" = Darwin ]; then ANDROID_HOME=$HOME/Library/Android/sdk; else ANDROID_HOME=$HOME/Android/Sdk; fi
  fi
  BENCH_SDK=$ANDROID_HOME
  BENCH_ADB="$BENCH_SDK/platform-tools/adb"
  BENCH_STOCK="$BENCH_SDK/emulator/emulator"
  BENCH_AVD_HOME=${ANDROID_AVD_HOME:-$HOME/.android/avd}
  [ -x "$BENCH_ADB" ] || bench_skip "no adb at $BENCH_ADB (emu -provision 36 installs platform-tools)"
  command -v timeout >/dev/null 2>&1 || bench_skip "no timeout, which ends an adb call that never answers (on a Mac: brew install coreutils)"
}

# emu: $BENCH_EMU when given (--emu), else this checkout's release build, built and signed here.
emu_ready() {
  if [ -z "${BENCH_EMU:-}" ]; then
    bench_log "building target/release/emu"
    (cd "$BENCH_REPO" && cargo build -q --release -p simee-emu) || bench_die "cargo build --release -p simee-emu failed"
    BENCH_EMU="$BENCH_REPO/target/release/emu"
  fi
  if [ "$(uname -s)" = Darwin ]; then
    codesign -s - -f --entitlements "$BENCH_REPO/scripts/hypervisor.entitlements" "$BENCH_EMU" 2>&1 | grep -v 'replacing existing signature' || true
  fi
}

# The arms of the scripts that compare emu with the SDK emulator:
#   emu, emu:K=V[,K=V]   this checkout's emu, with environment settings for an A/B arm
#   stock                the SDK emulator as it starts with no -gpu. On a Mac 37.2.13 then draws on the
#                        CPU, while emu draws on the GPU (#5426)
#   stock-gpu            the SDK emulator with -gpu host: like for like with emu on a Mac. A boot whose
#                        log doesn't say it ran on the host GPU ends the run
# A new arm's name goes through these, not through a match on the word "stock".
arm_tool() { # ARM: emu or stock
  case ${1%%:*} in
    emu) echo emu ;;
    stock | stock-gpu) echo stock ;;
    *) bench_die "arm $1: expected emu, stock, stock-gpu or emu:K=V" ;;
  esac
}
arm_label() { # ARM: its column in the result
  case $1 in
    stock) echo "SDK emulator" ;;
    stock-gpu) echo "SDK emulator (-gpu host)" ;;
    *) echo "$1" ;;
  esac
}
ARM_LABELS="emu,SDK emulator,SDK emulator (-gpu host)"
# The arms a script compares unless it is told: on a Mac the SDK emulator both ways.
android_arms() { if [ "$(uname -s)" = Darwin ]; then echo "emu stock stock-gpu"; else echo "emu stock"; fi; }
# arms_ready ARMS: checks the arms' names, and that the SDK emulator is there if one needs it.
arms_ready() {
  local arm tool
  for arm in $1; do
    tool=$(arm_tool "$arm") || exit 2
    [ "$tool" != stock ] || stock_ready
  done
}
# arm_avd BASE ARMS ARM: the AVD ARM boots. The two tools keep their userdata apart in one AVD, so
# BASE serves one arm of each; a second arm of the same tool gets an AVD of its own, or its first
# boot wouldn't be a first boot and its warm ones would start from the other arm's caches.
arm_avd() {
  local arm n=0 tool
  tool=$(arm_tool "$3")
  for arm in $2; do
    [ "$arm" != "$3" ] || break
    [ "$(arm_tool "$arm")" != "$tool" ] || n=$((n + 1))
  done
  if [ "$n" = 0 ]; then echo "$1"; else echo "$1-$((n + 1))"; fi
}
# arm_avds BASE ARMS: every AVD the arms boot, one per line.
arm_avds() { for arm in $2; do arm_avd "$1" "$2" "$arm"; done | sort -u; }

stock_ready() {
  [ -x "$BENCH_STOCK" ] || bench_skip "no SDK emulator at $BENCH_STOCK (the stock baseline)"
}

# image_dir DIR: sets IMAGE_DIR to a system image directory (relative to the SDK or absolute);
# skips the run when it isn't installed.
image_dir() {
  IMAGE_DIR=$1
  case $IMAGE_DIR in /*) ;; *) IMAGE_DIR="$BENCH_SDK/$IMAGE_DIR" ;; esac
  [ -f "$IMAGE_DIR/system.img" ] || bench_skip "no system image at $IMAGE_DIR (emu -provision <api> -tag <tag> installs one)"
}

# avd_create NAME SYSDIR [emu -create-avd options]: refuses a name that exists; deleted on exit.
# The AVD starts with no userdata, so its first boot is a real first boot: where emu's
# -create-avd would otherwise start it from a settled golden userdata, -no-golden is passed.
# AVD_MODE says which ran ("fresh, -no-golden", or "fresh" for an emu without golden userdata);
# the scripts put it in their notes. AVD_GOLDEN=1 leaves -no-golden out: the AVD is a clone of the
# image's golden, which the first create builds (minutes: a boot, a settle, a reboot, a settle).
avd_create() {
  local name=$1 sysdir=$2 nog=()
  shift 2
  [ -e "$BENCH_AVD_HOME/$name.avd" ] && bench_die "AVD $name already exists; not touching it"
  if [ "${AVD_GOLDEN:-0}" = 1 ]; then
    AVD_MODE="a clone of the image's golden (built on first use)"
  elif grep -q -- '-no-golden' < <("$BENCH_EMU" -help 2>&1); then
    nog=(-no-golden)
    AVD_MODE="fresh, -no-golden"
  else AVD_MODE=fresh; fi
  "$BENCH_EMU" -create-avd "$name" -sysdir "$sysdir" ${nog[@]+"${nog[@]}"} "$@" >"$BENCH_WORK/create-$name.log" 2>&1 ||
    {
      cat "$BENCH_WORK/create-$name.log" >&2
      bench_die "emu -create-avd $name failed"
    }
  bench_on_exit avd_delete "$name"
  bench_log "created AVD $name ($AVD_MODE)"
}
avd_delete() {
  local i
  [ -e "$BENCH_AVD_HOME/$1.avd" ] || [ -e "$BENCH_AVD_HOME/$1.ini" ] || return 0
  [ -n "${BENCH_KEEP_DEVICES:-}" ] && {
    bench_log "kept AVD $1"
    return 0
  }
  for i in 1 2 3 4 5; do
    "$BENCH_EMU" -delete-avd "$1" >/dev/null 2>&1 && {
      bench_log "deleted AVD $1"
      return 0
    }
    sleep 2
  done
  echo "could not delete AVD $1: $BENCH_EMU -delete-avd $1" >&2
}

# A port no emulator listens on (console N, adb N+1).
port_free() {
  local p
  for p in "$1" $(($1 + 1)); do
    if (exec 3<>"/dev/tcp/127.0.0.1/$p") 2>/dev/null; then return 1; fi
  done
  return 0
}
android_port() {
  port_free "$1" || bench_die "port $1 or $(($1 + 1)) is in use: pass --port with a free even port"
}

# guest_cpu LOG: what emu's LOG says runs an x86_64 guest's CPU, for a result's note: `guest CPU on KVM, on simee's own
# x86 board`, `guest CPU is simee's own x86-64 CPU, ...` or, from v0.6.0's emu, `guest CPU on TCG (...)` (in QEMU). Nothing on other hosts.
guest_cpu() {
  sed -n -E 's/^emu: (.*, )?(guest CPU (on|is) .*)/\2/p' "$1" 2>/dev/null | head -1
}

# android_launch ARM AVD PORT LOG [emulator args]: starts emu or the SDK emulator and returns at once.
# ARM is one of arm_tool's (stock-gpu adds -gpu host). Always -no-window -no-audio -no-boot-anim,
# and -no-snapshot-save unless SNAPSHOT_SAVE=1. Sets BOOT_T0 (when it was launched), BOOT_PID and
# BOOT_IDENT (its identity, recorded at launch: bench_pid_is). The identity is the start time and,
# for emu (which never re-execs), its command; the stock launcher may exec the real emulator, so it
# is identified by start time alone. The environment is stripped as scripts/android-bench.sh strips
# it (no Java on PATH), but for SIMEE_RENDERER_SOURCE, EMU_X86_BOARD and EMU_QEMU (with
# EMU_X86_BOARD=qemu an emu of v0.6.0 or older runs an x86_64 guest in QEMU, a newer one refuses; an arm's own settings win). BENCH_RENDERER=LIB64 has every emu arm load that lib64
# (-renderer: a release that isn't installed).
android_launch() {
  local arm=$1 avd=$2 port=$3 log=$4 bin track_cmd=""
  shift 4
  local envs=() own=()
  case ${arm%%:*} in
    stock) bin=$BENCH_STOCK ;;
    stock-gpu)
      bin=$BENCH_STOCK
      own=(-gpu host)
      ;;
    emu)
      bin=$BENCH_EMU
      track_cmd=$bin
      own=(-verbose -profile full)
      [ -z "${BENCH_RENDERER:-}" ] || own+=(-renderer "$BENCH_RENDERER")
      ;;
    *) bench_die "arm $arm: expected emu, stock, stock-gpu or emu:K=V" ;;
  esac
  # The SDK emulator saves a quickboot snapshot on exit unless told not to; SNAPSHOT_SAVE=1 lets it.
  [ "${SNAPSHOT_SAVE:-0}" = 1 ] || own+=(-no-snapshot-save)
  case $arm in *:*) IFS=, read -r -a envs <<<"${arm#*:}" ;; *) ;; esac
  BOOT_T0=$(now)
  env -i HOME="$HOME" USER="${USER:-$(id -un)}" TMPDIR="${TMPDIR:-/tmp}" PATH="/usr/bin:/bin:/usr/sbin:/sbin" \
    ANDROID_HOME="$BENCH_SDK" ANDROID_SDK_ROOT="$BENCH_SDK" ${ANDROID_AVD_HOME:+ANDROID_AVD_HOME="$ANDROID_AVD_HOME"} \
    ${SIMEE_RENDERER_SOURCE:+SIMEE_RENDERER_SOURCE="$SIMEE_RENDERER_SOURCE"} \
    ${EMU_X86_BOARD:+EMU_X86_BOARD="$EMU_X86_BOARD"} ${EMU_QEMU:+EMU_QEMU="$EMU_QEMU"} \
    ${envs[@]+"${envs[@]}"} "$bin" -avd "$avd" -port "$port" -no-window -no-audio -no-boot-anim \
    ${own[@]+"${own[@]}"} "$@" >"$log" 2>&1 &
  BOOT_PID=$!
  bench_track "$BOOT_PID" "$track_cmd"
  BOOT_IDENT=$(bench_identity "$BOOT_PID")
}
# boot_evidence ARM PORT LOG PID: what a device that didn't finish its boot still says, kept before anything stops it, in
# BENCH_OUT/failed-boots/. Every question has a time limit, and nothing here resets the adb server other runs share: a
# server of its own, which looks for no other emulator and is ended here, asks Android for its log over a new connection.
boot_evidence() {
  local dir q server=$(($2 + 20000)) BOOT_CALL_TIMEOUT=${BOOT_CALL_TIMEOUT:-10}
  dir="$BENCH_OUT/failed-boots/$BENCH_NAME-$(date +%Y%m%d-%H%M%S)-${1//[^A-Za-z0-9._-]/_}"
  mkdir -p "$dir" || return 0
  cp "$3" "$dir/emulator.log"
  {
    echo "== adb devices -l" && boot_adb devices -l
    for q in get-state "shell echo answers" "shell getprop sys.boot_completed" "emu avd status" "emu avd name" "emu network status" "emu power display"; do
      echo "== $q"
      # shellcheck disable=SC2086 # the question's words
      boot_adb -s "emulator-$2" $q
      echo "exit $?"
    done
  } >"$dir/adb.txt" 2>&1
  [ "$(uname -s)" != Darwin ] || BENCH_CALL_TIMEOUT=20 with_timeout sample "$4" 2 -file "$dir/sample.txt" >/dev/null 2>&1
  (
    export ANDROID_ADB_SERVER_PORT=$server ADB_LOCAL_TRANSPORT_MAX_PORT=5553
    boot_adb connect "127.0.0.1:$(($2 + 1))"
    boot_adb -s "127.0.0.1:$(($2 + 1))" shell 'getprop; ps -A; logcat -d -b all'
    boot_adb kill-server
  ) >"$dir/new-connection.txt" 2>&1
  bench_log "kept what the failed boot still said in $dir"
}
# android_boot ARM AVD PORT LOG [emulator args]: android_launch, then waits for sys.boot_completed
# (BOOT_TIMEOUT s, default 600). Also sets BOOT_S (launch to sys.boot_completed), ADB_S (launch to
# adb listing the device), PEAK_RSS_MB; returns 1 when it didn't boot. Ends the run when emu used
# Google's renderer in place of simee's own, or stock-gpu didn't draw on the host GPU.
android_boot() {
  local arm=$1 port=$3 log=$4 deadline serial="emulator-$3" tick=0 r
  android_launch "$@"
  BOOT_S=""
  ADB_S=""
  PEAK_RSS_MB=0
  deadline=$((SECONDS + ${BOOT_TIMEOUT:-600}))
  while [ "$SECONDS" -lt "$deadline" ]; do
    kill -0 "$BOOT_PID" 2>/dev/null || {
      bench_log "$arm exited; see $log"
      tail -5 "$log" >&2
      return 1
    }
    tick=$((tick + 1))
    if [ $((tick % 4)) -eq 1 ]; then
      r=$(rss_mb "$BOOT_PID")
      [ "${r:-0}" -gt "$PEAK_RSS_MB" ] && PEAK_RSS_MB=$r
    fi
    [ -z "$ADB_S" ] && grep -q device < <(boot_adb -s "$serial" get-state 2>/dev/null) && ADB_S=$(since "$BOOT_T0")
    if [ -n "$ADB_S" ] && [ "$(boot_adb -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then
      BOOT_S=$(since "$BOOT_T0")
      r=$(emu_not_simees_renderer "$log") && bench_die "$arm didn't run simee's renderer: $r"
      [ "${arm%%:*}" != emu ] || [ -z "${BENCH_RENDERER:-}" ] || ! r=$(emu_not_renderer "$log" "$BENCH_RENDERER") || bench_die "$arm didn't load $BENCH_RENDERER: $r"
      [ "${arm%%:*}" != stock-gpu ] || ! r=$(stock_gpu_wrong "$log") || bench_die "$arm didn't draw on the host GPU: $r"
      return 0
    fi
    sleep 0.25
  done
  bench_log "$arm: no sys.boot_completed in ${BOOT_TIMEOUT:-600} s; the end of its log:"
  tail -5 "$log" >&2
  boot_evidence "$arm" "$port" "$log" "$BOOT_PID"
  return 1
}
# Stops the device android_boot started: the console's kill, then SIGINT/SIGTERM by PID. The
# kill goes out only while PID is still the process android_boot started (a tracked PID that has
# exited and been reused gets neither the kill nor a signal).
android_stop() {
  local pid=$1 port=$2 i ident
  if ident=$(bench_identity "$pid") && ! bench_pid_is "$pid" "$ident"; then
    bench_untrack "$pid"
    return 0
  fi
  boot_adb -s "emulator-$port" emu kill >/dev/null 2>&1
  for i in $(seq 1 150); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  bench_stop_pid "$pid"
}
# Seconds from now until the launcher has focus (dumpsys window), polled each second, or "never".
launcher_s() {
  local serial=$1 t0=$2 deadline=$((SECONDS + ${3:-120}))
  while [ "$SECONDS" -lt "$deadline" ]; do
    grep -qi launcher < <(boot_adb -s "$serial" shell dumpsys window 2>/dev/null | grep mCurrentFocus) && {
      since "$t0" 1
      return
    }
    sleep 1
  done
  echo never
}

# --- iOS ---------------------------------------------------------------------------------------

ios_env() {
  [ "$(uname -s)" = Darwin ] || bench_skip "iOS needs macOS with Xcode"
  # shellcheck source=../xcode-env.sh
  . "$(dirname "${BASH_SOURCE[0]}")/../xcode-env.sh"
  xcrun simctl help >/dev/null 2>&1 || bench_skip "no simctl (Xcode with a simulator runtime)"
}
# simee: $BENCH_SIMEE when given (--simee), else this checkout's release build.
simee_ready() {
  if [ -z "${BENCH_SIMEE:-}" ]; then
    bench_log "building target/release/simee"
    (cd "$BENCH_REPO" && cargo build -q --release -p simee) || bench_die "cargo build --release -p simee failed"
    BENCH_SIMEE="$BENCH_REPO/target/release/simee"
  fi
  [ -x "$BENCH_SIMEE" ] || bench_die "no simee at $BENCH_SIMEE"
}
# The newest available iOS runtime's identifier.
ios_runtime() {
  xcrun simctl list runtimes -j | python3 -I -c '
import json, sys
rs = [r for r in json.load(sys.stdin)["runtimes"] if r.get("isAvailable") and r.get("platform", "iOS") == "iOS" and ".iOS-" in r["identifier"]]
rs.sort(key=lambda r: [int(x) for x in r["version"].split(".")])
print(rs[-1]["identifier"] if rs else "")'
}
# ios_create NAME TYPE RUNTIME: a new simulator (simctl create), its UDID in IOS_UDID; deleted on
# exit. (Not in a command substitution: the cleanup has to register in this shell.)
ios_create() {
  IOS_UDID=$(xcrun simctl create "$1" "$2" "$3") || bench_die "simctl create $1 '$2' $3 failed"
  bench_on_exit ios_delete "$IOS_UDID"
  bench_log "created simulator $1 $IOS_UDID"
}
ios_delete() {
  grep -qF "($1)" < <(xcrun simctl list devices) || return 0
  [ -n "${BENCH_KEEP_DEVICES:-}" ] && {
    bench_log "kept simulator $1"
    return 0
  }
  xcrun simctl shutdown "$1" >/dev/null 2>&1
  xcrun simctl delete "$1" && bench_log "deleted simulator $1"
}
# Shut down one of this run's simulators and wait until it says so.
ios_shutdown() {
  local i
  xcrun simctl shutdown "$1" >/dev/null 2>&1
  for i in $(seq 1 60); do
    grep -q '(Shutdown)' < <(xcrun simctl list devices | grep -F "$1") && return 0
    sleep 1
  done
  return 1
}
# serve_start SIMEE SOCKET: `simee serve` on SOCKET, tracked; returns once the socket exists.
serve_start() {
  local i
  SIMEE_SOCKET=$2 "$1" serve >"$BENCH_WORK/serve-$$-$RANDOM.log" 2>&1 &
  SERVE_PID=$!
  bench_track "$SERVE_PID"
  for i in $(seq 1 100); do
    [ -S "$2" ] && return 0
    sleep 0.1
  done
  bench_die "simee serve didn't open $2"
}
# ios_tree_cpu UDID PS_FILE: the simulator's launchd_sim tree in a `ps -Ao pid=,ppid=,time=,args=`
# snapshot, one "pid cpu-s" line per process; status 1 when the simulator has no launchd_sim.
ios_tree_cpu() {
  awk -v udid="/$1/" '
    function secs(t,   p, n, s, i, d) { d = 0; if (index(t, "-")) { split(t, p, "-"); d = p[1]; t = p[2] }
      n = split(t, p, ":"); s = 0; for (i = 1; i <= n; i++) s = s * 60 + p[i]; return d * 86400 + s }
    { pid = $1; parent[pid] = $2; cpu[pid] = secs($3); pids[++np] = pid
      if (($4 == "launchd_sim" || $4 ~ /\/launchd_sim$/) && index($0, udid)) root = pid }
    END {
      if (root == "") exit 1
      member[root] = 1; grown = 1
      while (grown) { grown = 0; for (i = 1; i <= np; i++) { p = pids[i]; if (!(p in member) && (parent[p] in member)) { member[p] = 1; grown = 1 } } }
      for (p in member) printf "%s %.2f\n", p, cpu[p]
    }' "$2"
}
# ios_idle UDID SECONDS: the simulator's process tree over the next SECONDS, printed as
# "<CPU, % of a core> <footprint, MB> <processes>" (footprint: `footprint`'s summary over the tree's
# processes at the end, dirty memory with shared pages once; "none" when it printed none); status 1
# when the simulator has no launchd_sim.
ios_idle() {
  local a="$BENCH_WORK/ios-idle-a" b="$BENCH_WORK/ios-idle-b" pct fp n pids
  ps -Ao pid=,ppid=,time=,args= >"$a"
  sleep "$2"
  ps -Ao pid=,ppid=,time=,args= >"$b"
  ios_tree_cpu "$1" "$b" >"$b.tree" || return 1
  ios_tree_cpu "$1" "$a" >"$a.tree" || : >"$a.tree"
  pct=$(awk -v s="$2" 'FNR == NR { before[$1] = $2; next } { d = $2 - ((($1) in before) ? before[$1] : 0); if (d > 0) t += d }
    END { printf "%.1f\n", 100 * t / s }' "$a.tree" "$b.tree")
  n=$(wc -l <"$b.tree" | tr -d ' ')
  pids=$(awk '{ printf "%s ", $1 }' "$b.tree")
  # shellcheck disable=SC2086 # one argument per PID
  fp=$(footprint --noCategories $pids 2>/dev/null | awk '/Summary Footprint:/ { v = $3; if ($4 == "GB") v *= 1024; if ($4 == "KB") v /= 1024; printf "%d\n", v }')
  echo "$pct ${fp:-none} $n"
}
# SOCK_DIR: a short directory for unix sockets (the 104-byte sun_path limit rules out a long
# TMPDIR), removed on exit.
sock_dir() {
  SOCK_DIR=$(mktemp -d /tmp/sb.XXXXXX)
  bench_on_exit rm -rf "$SOCK_DIR"
}

# cpu_timed CMD...: runs CMD (output to $BENCH_WORK/cpu_timed.log) and prints "wall_s cpu_s rc",
# where cpu_s is the user + system time of CMD and every child it waited for (getrusage), which
# other load on the host doesn't inflate.
cpu_timed() {
  python3 -I -c '
import resource, subprocess, sys, time
t = time.monotonic()
with open(sys.argv[1], "w") as log:
    r = subprocess.run(sys.argv[2:], stdout=log, stderr=subprocess.STDOUT)
u = resource.getrusage(resource.RUSAGE_CHILDREN)
print(f"{time.monotonic() - t:.1f} {u.ru_utime + u.ru_stime:.1f} {r.returncode}")' "$BENCH_WORK/cpu_timed.log" "$@"
}
