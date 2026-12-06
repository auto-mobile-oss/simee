#!/usr/bin/env bash
# What `observe` and `watch` cost on an Android AVD booted by emu (#2104), beside AutoMobile's
# CtrlProxy and `uiautomator dump` on the same AVD and screen (#2122): the time to a parsed
# accessibility tree, cold and warm, its size, the time from an input to the first diff or push, the
# reader's CPU in the guest, and what an idle screen pushes.
#
#   scripts/bench/ui-observe.sh [--image DIR] [--port N] [--observes N] [--inputs N] [--dumps N]
#                               [--idle S] [--settle S] [--ctrlproxy-apk APK | --no-ctrlproxy]
#                               [--dry-run] [--rounds N] [--quick] [--out DIR]
#
# One AVD (phone 1080x2400@420, 4 vCPUs, 2 GB), created and deleted by the run, booted once
# (uncounted) and left on the Contacts app's new-contact form (two to six text fields, the keyboard
# up), so the tree has an app, the keyboard and SystemUI windows. Each round, one arm at a time
# (scripts/bench/ui-observe-call.py and ui-observe-ref.py do the calls; inputs go through one
# `simee serve` for every arm, so only the reader differs):
#   simee        cold: kill the reader (the dex stays pushed), then time one `observe`, the reader's
#                start included. warm: --observes (50) `observe` calls: wall time p50 and p95 on the
#                host, the reader's own read time p50, the reply's bytes, the tree's windows and
#                nodes. watch: --inputs (20) `type` calls of one letter into the focused field,
#                1.5 s apart, with a `watch` long poll on a second connection: from sending `type`
#                to the first diff frame after it (p50, p95), the diff's bytes, inputs with no diff.
#                cpu: the reader's user + system time over the watch phase (guest /proc), % of a
#                core. idle: --idle (60) s with no input, the long poll running: diffs per minute.
#   ctrlproxy    AutoMobile's CtrlProxy (dev.jasonpearson.automobile.ctrlproxy), installed once from
#                --ctrlproxy-apk (default: the newest APK AutoMobile verified into
#                ~/.auto-mobile/cache/ctrl-proxy) and enabled as an accessibility service only for
#                its arm, simee's reader stopped. cold: enabling the service to the first
#                `request_hierarchy` reply. warm: --observes `request_hierarchy` calls over its
#                WebSocket (adb forward): host wall time p50 and p95, its own extraction time p50
#                (perfTiming `extractHierarchy`: the extractionTimeMs it logs), bytes, nodes. watch:
#                the same `type` inputs, timed to the first unsolicited `hierarchy_update` push.
#                idle: pushes per minute over --idle s.
#   uiautomator  the stock reference, simee's reader stopped: --dumps (10) `adb exec-out uiautomator
#                dump /dev/tty`, host wall time to a parsed tree p50 and p95, bytes, nodes (the
#                focused window only).
# --dry-run prints the plan and exits: no gate, no build, no AVD. --quick: one round, 10 observes,
# 6 inputs, 3 dumps, --idle 15, --settle 5. --settle is the seconds after boot before the first
# round (default 20). --no-ctrlproxy (or no APK) leaves that arm out and the note says so.
# Reproduces docs/benchmarks.md "Observe and watch" once it has rows; a run with --no-quiet-gate is a
# smoke run and publishes nothing. iOS's arms are scripts/bench/ios-observe.sh's (#2122).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=""
port=5740
observes=""
inputs=""
dumps=""
idle=""
settle=""
cp_apk=""
cp=1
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
    --dumps)
      dumps=$2
      shift 2
      ;;
    --idle)
      idle=$2
      shift 2
      ;;
    --settle)
      settle=$2
      shift 2
      ;;
    --ctrlproxy-apk)
      cp_apk=$2
      shift 2
      ;;
    --no-ctrlproxy)
      cp=0
      shift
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
  dumps=${dumps:-3}
  idle=${idle:-15}
  settle=${settle:-5}
fi
observes=${observes:-50}
inputs=${inputs:-20}
dumps=${dumps:-10}
idle=${idle:-60}
settle=${settle:-20}
for v in observes inputs dumps idle settle port; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a number" ;; *) ;; esac
done
[ "$observes" -ge 1 ] || bench_die "--observes needs at least 1"
[ "$inputs" -ge 1 ] || bench_die "--inputs needs at least 1"
[ "$dumps" -ge 1 ] || bench_die "--dumps needs at least 1"
if [ "$cp" = 1 ] && [ -z "$cp_apk" ]; then
  # AutoMobile names each APK it verified by its SHA-256; the newest is the one it installs today.
  cp_apk=$(find "$HOME/.auto-mobile/cache/ctrl-proxy" -maxdepth 1 -name 'control-proxy-*.apk' -exec ls -t {} + 2>/dev/null | head -1)
fi
if [ "$cp" = 1 ] && [ ! -f "$cp_apk" ]; then
  bench_log "no CtrlProxy APK (${cp_apk:-none in ~/.auto-mobile/cache/ctrl-proxy}; run AutoMobile once on a device, or pass --ctrlproxy-apk): the ctrlproxy arm is left out"
  cp=0
fi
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
  arms          simee, $([ "$cp" = 1 ] && echo "ctrlproxy ($cp_apk), " || echo "(no ctrlproxy), ")uiautomator
  per round     simee: cold observe (reader killed first), $observes warm observes, $inputs typed letters with a watch long poll, ${idle} s idle
                ctrlproxy: enable to first tree, $observes request_hierarchy calls, the same $inputs inputs timed to its push, ${idle} s idle
                uiautomator: $dumps dumps
  measures      observe cold and warm p50/p95 (ms), reader read or extraction time p50, reply bytes, tree nodes,
                input to first diff or push p50/p95 (ms), diff bytes, inputs missed, idle pushes per minute,
                reader CPU (simee, % of a core, guest /proc)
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
if [ "$cp" = 1 ]; then
  "$BENCH_ADB" -s "$serial" install -r -g "$cp_apk" >"$BENCH_WORK/cp-install.log" 2>&1 || {
    tail -3 "$BENCH_WORK/cp-install.log" >&2
    bench_die "installing CtrlProxy ($cp_apk) failed"
  }
  bench_log "installed CtrlProxy from $cp_apk (enabled only during its arm)"
fi
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# samples ARM OUTPUT KEY:MEASURE...: one bench_sample per key the output has.
samples() {
  local arm=$1 out=$2 pair v
  shift 2
  for pair in "$@"; do
    v=$(field "${pair%%:*}" "$out")
    [ -n "$v" ] && bench_sample "$arm" "${pair#*:}" "$v"
  done
}
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  if out=$("$BENCH_DIR/ui-observe-call.py" "$sock" "$serial" "$BENCH_ADB" "$serial" "$observes" "$inputs" "$idle" 2>"$BENCH_WORK/call.err"); then
    out=$(printf '%s' "$out" | tr '\n' ' ')
    bench_log "simee: $out"
    samples simee "$out" "cold_ms:observe cold, ms" "warm_p50_ms:observe warm p50, ms" "warm_p95_ms:observe warm p95, ms" \
      "read_p50_ms:reader read p50, ms" "observe_bytes:observe reply, bytes" "windows:tree windows" "nodes:tree nodes" \
      "watch_p50_ms:watch diff p50, ms" "watch_p95_ms:watch diff p95, ms" "diff_bytes:watch diff reply, bytes" \
      "missed:inputs with no diff" "idle_per_min:idle pushes per minute" "reader_cpu_pct:reader CPU, % of a core"
  else
    tail -3 "$BENCH_WORK/call.err" >&2
    bench_sample simee "observe warm p50, ms" failed
  fi
  if [ "$cp" = 1 ]; then
    if out=$("$BENCH_DIR/ui-observe-ref.py" ctrlproxy "$sock" "$serial" "$BENCH_ADB" "$serial" "$observes" "$inputs" "$idle" 2>"$BENCH_WORK/cp.err"); then
      out=$(printf '%s' "$out" | tr '\n' ' ')
      bench_log "ctrlproxy: $out"
      samples ctrlproxy "$out" "cp_cold_ms:observe cold, ms" "cp_warm_p50_ms:observe warm p50, ms" "cp_warm_p95_ms:observe warm p95, ms" \
        "cp_extract_p50_ms:reader read p50, ms" "cp_bytes:observe reply, bytes" "cp_windows:tree windows" "cp_nodes:tree nodes" \
        "cp_watch_p50_ms:watch diff p50, ms" "cp_watch_p95_ms:watch diff p95, ms" "cp_push_bytes:watch diff reply, bytes" \
        "cp_missed:inputs with no diff" "cp_idle_per_min:idle pushes per minute"
    else
      tail -3 "$BENCH_WORK/cp.err" >&2
      bench_sample ctrlproxy "observe warm p50, ms" failed
    fi
  fi
  if out=$("$BENCH_DIR/ui-observe-ref.py" uiautomator "$BENCH_ADB" "$serial" "$dumps" 2>"$BENCH_WORK/ua.err"); then
    out=$(printf '%s' "$out" | tr '\n' ' ')
    bench_log "uiautomator: $out"
    samples uiautomator "$out" "ua_p50_ms:observe warm p50, ms" "ua_p95_ms:observe warm p95, ms" \
      "ua_bytes:observe reply, bytes" "ua_nodes:tree nodes"
  else
    tail -3 "$BENCH_WORK/ua.err" >&2
    bench_sample uiautomator "observe warm p50, ms" failed
  fi
done
bench_stop_pid "$SERVE_PID" 5
android_stop "$BOOT_PID" "$port"
cp_note="CtrlProxy from $(basename "${cp_apk:-none}"), enabled only for its arm; its 'reader read' is its perfTiming extractHierarchy, its 'watch diff' the first unsolicited hierarchy_update push"
[ "$cp" = 1 ] || cp_note="no CtrlProxy arm (--no-ctrlproxy or no APK)"
bench_finish "simee,ctrlproxy,uiautomator" "AVD $IMAGE_DIR ($AVD_MODE), 4 vCPUs, Contacts new-contact form, $observes observes, $inputs typed letters (simee serve's type, every arm), ${idle} s idle and $dumps uiautomator dumps per round, ${settle} s settle. Host wall times on the host's monotonic clock. $cp_note. uiautomator dump reads the focused window only. iOS arms: ios-observe.sh."
