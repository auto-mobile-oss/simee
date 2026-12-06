#!/usr/bin/env bash
# What `observe` and `watch` cost on an Android AVD booted by emu (#2104): the time to a parsed
# accessibility tree, cold and warm, its size, the time from an input to the first `watch` diff, and
# the reader's CPU in the guest. simee's side only: CtrlProxy, the baseline #2104 names, is #2122.
#
#   scripts/bench/ui-observe.sh [--image DIR] [--port N] [--observes N] [--inputs N] [--settle S]
#                               [--dry-run] [--rounds N] [--quick] [--out DIR]
#
# One AVD (phone 1080x2400@420, 4 vCPUs, 2 GB), created and deleted by the run, booted once
# (uncounted) and left on the Contacts app's new-contact form (two to six text fields, the keyboard
# up), so the tree has an app, the keyboard and SystemUI windows. Each round, through one
# `simee serve` (scripts/bench/ui-observe-call.py does the calls):
#   cold    kill the reader (the dex stays pushed), then time one `observe`: the reader's start included
#   warm    --observes (50) `observe` calls one after another: wall time p50 and p95 on the host, the
#           reader's own read time p50, the reply's bytes, the tree's windows and nodes
#   watch   --inputs (20) `type` calls of one letter into the focused field, 1.5 s apart, with a
#           `watch` long poll on a second connection: from sending `type` to the first diff frame
#           that arrives after it (p50, p95), the diff's bytes; inputs with no diff are counted
#   cpu     the reader process's user + system time over the watch phase (guest /proc), % of a core
# --dry-run prints the plan and exits: no gate, no build, no AVD. --quick: one round, 10 observes,
# 6 inputs, --settle 5. --settle is the seconds after boot before the first round (default 20).
# Reproduces docs/benchmarks.md "Observe and watch" once it has rows; a run with --no-quiet-gate is a
# smoke run and publishes nothing.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=""
port=5740
observes=""
inputs=""
settle=""
dry=0
while [ $# -gt 0 ]; do
  case $1 in
    --image)
      image=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    --observes)
      observes=$2
      shift 2
      ;;
    --inputs)
      inputs=$2
      shift 2
      ;;
    --settle)
      settle=$2
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  observes=${observes:-10}
  inputs=${inputs:-6}
  settle=${settle:-5}
fi
observes=${observes:-50}
inputs=${inputs:-20}
settle=${settle:-20}
for v in observes inputs settle port; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a number" ;; *) ;; esac
done
[ "$observes" -ge 1 ] || bench_die "--observes needs at least 1"
[ "$inputs" -ge 1 ] || bench_die "--inputs needs at least 1"
[ "$port" -ge 5700 ] || bench_die "--port $port: benchmarks use ports 5700 and up"
bench_refuse_protected_port "$port"
if [ -z "$image" ]; then
  if [ "$(uname -m)" = x86_64 ]; then image=system-images/android-36/google_apis/x86_64; else image=system-images/android-36/google_apis/arm64-v8a; fi
fi

if [ "$dry" = 1 ]; then
  cat <<PLAN
ui-observe.sh plan (dry run: nothing is built, created or booted)
  image         $image
  AVD           bench-uiobs-<pid>: emu -create-avd -no-golden -cores 4 -memory 2048 -lcd 1080x2400@420
  port          console $port, adb $((port + 1))
  screen        the Contacts app's new-contact form, keyboard up, ${settle} s settle after boot
  rounds        $BENCH_ROUNDS
  per round     cold observe (reader killed first), $observes warm observes, $inputs typed letters with a watch long poll
  measures      observe cold and warm p50/p95 (ms), reader read time p50, reply bytes, tree nodes,
                input to first diff p50/p95 (ms), diff bytes, reader CPU (% of a core, guest /proc)
  quiet gate    $([ "$BENCH_QUIET_GATE" = 1 ] && echo "on (scripts/bench/quiet.sh)" || echo "off (--no-quiet-gate): a smoke run, not publishable")
  result        ${BENCH_OUT:-bench/results}/ui-observe-<time>.json and its .host.json
  check         python3 -I scripts/bench/summarize.py check <result.json>
PLAN
  exit 0
fi

android_env
image_dir "$image"
android_port "$port"
bench_start ui-observe
emu_ready
simee_ready
serial="emulator-$port"
avd="bench-uiobs-$$"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 1080x2400@420
android_boot emu "$avd" "$port" "$BENCH_WORK/boot.log" || bench_die "$avd didn't boot"
bench_log "first boot ${BOOT_S}s (not counted)"
"$BENCH_ADB" -s "$serial" shell 'settings put system screen_off_timeout 1800000; svc power stayon true' >/dev/null
sleep "$settle"
sock_dir
sock="$SOCK_DIR/s.sock"
serve_start "$BENCH_SIMEE" "$sock"
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  out=$("$BENCH_DIR/ui-observe-call.py" "$sock" "$serial" "$BENCH_ADB" "$serial" "$observes" "$inputs" 2>"$BENCH_WORK/call.err") || {
    tail -3 "$BENCH_WORK/call.err" >&2
    bench_sample simee "observe warm p50, ms" failed
    continue
  }
  out=$(printf '%s' "$out" | tr '\n' ' ')
  bench_log "$out"
  for pair in "cold_ms:observe cold, ms" "warm_p50_ms:observe warm p50, ms" "warm_p95_ms:observe warm p95, ms" \
    "read_p50_ms:reader read p50, ms" "observe_bytes:observe reply, bytes" "nodes:tree nodes" \
    "watch_p50_ms:watch diff p50, ms" "watch_p95_ms:watch diff p95, ms" "diff_bytes:watch diff reply, bytes" \
    "missed:inputs with no diff" "reader_cpu_pct:reader CPU, % of a core"; do
    v=$(field "${pair%%:*}" "$out")
    [ -n "$v" ] && bench_sample simee "${pair#*:}" "$v"
  done
done
bench_stop_pid "$SERVE_PID" 5
android_stop "$BOOT_PID" "$port"
bench_finish "simee" "AVD $IMAGE_DIR ($AVD_MODE), 4 vCPUs, Contacts new-contact form, $observes observes and $inputs typed letters per round, ${settle} s settle. Host times through simee serve's socket; simee only, no CtrlProxy baseline (#2122)."
