#!/usr/bin/env bash
# What `observe` costs on an iOS simulator, beside AutoMobile's iOS CtrlProxy on the same simulator
# and screen (#2122): the time to a whole accessibility tree per call, cold and warm (p50, p95), the
# reader's own time, the reply's size and the tree it holds, on a settled home screen and on a list
# that scrolls itself.
#
#   scripts/bench/ios-observe.sh [--udid UDID | --device-type TYPE --runtime ID] [--observes N]
#                                [--settle S] [--simee BIN] [--am-dir DIR | --no-ctrlproxy]
#                                [--dry-run] [--rounds N] [--quick] [--out DIR]
#
# The simulator is a new one (--device-type, default iPhone 17, on --runtime, default the newest iOS)
# that the run creates, boots once with `simee boot` (uncounted) and deletes, or with --udid one
# already booted, which the run uses as it finds it and leaves booted. The sample app
# docs/research/swiftui-updates (release, swiftc) is installed for the list scene. Every call goes
# through one `simee serve`; scripts/bench/ios-observe-call.py makes them. Each round, per scene:
#   home         the Home button, then --settle s (10): SpringBoard's home screen, nothing moving
#   list         the sample app launched with `-autodrive 1` (the list scrolls once a second, a
#                counter ticks 4 times a second), then --settle s
# then both arms, their order alternating from round to round:
#   simee        cold: `observe_stop` (the in-device accessibility helper exits), then one `observe`,
#                the helper's start included. warm: --observes (30) `observe` calls: host wall time
#                p50 and p95, the helper's own read_ms p50, the reply's bytes, windows and nodes.
#   ctrlproxy    AutoMobile's CtrlProxy (its XCTest runner on the simulator), started once per run by
#                a private AutoMobile daemon (scripts/automobile-daemon.sh: `getApple`, then one
#                `observe`; both times are logged, not sampled) from the
#                AutoMobile checkout (--am-dir, else $AUTO_MOBILE_DIR, else ../auto-mobile), then
#                driven over its WebSocket as AutoMobile drives it: --observes `request_hierarchy`
#                calls: host wall time p50 and p95, its perfTiming root's durationMs p50 (its own
#                time), the reply's bytes, windows and nodes. Leave it out with --no-ctrlproxy; when
#                AutoMobile can't start it, the run says why and keeps the simee arm.
# --dry-run prints the plan and exits: no gate, no build, no simulator. --quick: one round,
# --observes 10, --settle 5.
# The two arms read different trees: simee reads every window of the simulator (18 windows and 388
# nodes on the home screen), CtrlProxy only the key window (1 window and 69 nodes), so the latency
# gap is not a like-for-like speed comparison; compare the trees (windows, nodes) beside the times.
# The timings differ in one more way: simee's wall time includes parsing the reply's JSON, CtrlProxy's
# stops at the last WebSocket frame, before its reply is parsed.
# Reproduces docs/benchmarks.md "Observe on iOS" once it has rows; a run with --no-quiet-gate is a
# smoke run and publishes nothing. Android's arms are scripts/bench/ui-observe.sh's.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
type="iPhone 17"
runtime=""
udid=""
observes=""
settle=""
am_dir=""
cp=1
dry=0
app_id=dev.simee.research.updates
while [ $# -gt 0 ]; do
  case $1 in
    --udid)
      udid=$(printf %s "$2" | tr '[:lower:]' '[:upper:]')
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
    --observes)
      observes=$2
      shift 2
      ;;
    --settle)
      settle=$2
      shift 2
      ;;
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    --am-dir)
      am_dir=$2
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
  settle=${settle:-5}
fi
observes=${observes:-30}
settle=${settle:-10}
for v in observes settle; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a whole number" ;; *) ;; esac
done
[ "$observes" -ge 1 ] || bench_die "--observes needs at least 1"
[ -z "$udid" ] || bench_refuse_protected "$udid"
# shellcheck source=../am-checkout.sh
. "$BENCH_REPO/scripts/am-checkout.sh"
if [ "$cp" = 1 ] && ! am_dir=$(am_checkout "$am_dir" 2>&1); then
  bench_log "$am_dir: the ctrlproxy arm is left out"
  cp=0
fi

if [ "$dry" = 1 ]; then
  cat <<PLAN
ios-observe.sh plan (dry run: nothing is built, created or booted)
  device        $([ -n "$udid" ] && echo "$udid (booted, left booted)" || echo "$type, runtime ${runtime:-the newest iOS runtime}, created, booted with simee boot and deleted")
  rounds        $BENCH_ROUNDS
  scenes        home (Home button, ${settle} s settle), list (docs/research/swiftui-updates -autodrive 1, ${settle} s settle)
  arms          simee$([ "$cp" = 1 ] && echo ", ctrlproxy (AutoMobile at $am_dir)" || echo " (no ctrlproxy)"), order alternating by round
  per scene     simee: observe_stop, one cold observe, $observes warm observes
                ctrlproxy: $observes request_hierarchy calls over its WebSocket (its runner started once per run)
  measures      observe cold (simee) and warm p50/p95 (ms), the reader's own time p50, reply bytes, windows, nodes
  quiet gate    $([ "$BENCH_QUIET_GATE" = 1 ] && echo "on (scripts/bench/quiet.sh)" || echo "off (--no-quiet-gate): a smoke run, not publishable")
  result        ${BENCH_OUT:-bench/results}/ios-observe-<time>.json and its .host.json
  check         python3 -I scripts/bench/summarize.py check <result.json>
PLAN
  exit 0
fi

ios_env
if [ -n "$udid" ]; then
  grep -qF "($udid) (Booted)" < <(xcrun simctl list devices) || bench_die "--udid $udid is not a booted simulator"
  bench_target "$udid"
  # The note names what was measured: the simulator's own type and runtime.
  read -r runtime type < <(xcrun simctl list devices -j | python3 -I -c '
import json, sys
for rt, ds in json.load(sys.stdin)["devices"].items():
    for d in ds:
        if d["udid"].lower() == sys.argv[1].lower():
            print(rt, d.get("deviceTypeIdentifier", "").rsplit(".", 1)[-1])' "$udid")
else
  runtime=${runtime:-$(ios_runtime)}
  [ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
fi
bench_start ios-observe
simee_ready
"$BENCH_REPO/docs/research/swiftui-updates/build.sh" "$BENCH_WORK" release >"$BENCH_WORK/build.out" 2>&1 ||
  {
    cat "$BENCH_WORK/build.out" >&2
    bench_die "building the sample app failed"
  }
own_sim=0
if [ -z "$udid" ]; then
  own_sim=1
  ios_create "simee-bench-iosobs-$$" "$type" "$runtime"
  udid=$IOS_UDID
  SIMEE_IN_PROCESS=1 "$BENCH_SIMEE" boot "$udid" --timeout 600 >"$BENCH_WORK/boot.out" 2>&1 ||
    {
      cat "$BENCH_WORK/boot.out" >&2
      bench_die "simee boot $udid failed"
    }
fi
# A --udid simulator is the user's: uninstall the sample app only when this run put it there.
had_app=0
xcrun simctl get_app_container "$udid" "$app_id" >/dev/null 2>&1 && had_app=1
xcrun simctl install "$udid" "$BENCH_WORK/UpdatesSample-release.app" || bench_die "installing the sample app failed"
[ "$had_app" = 1 ] || bench_on_exit xcrun simctl uninstall "$udid" "$app_id"
sock_dir
sock="$SOCK_DIR/s.sock"
serve_start "$BENCH_SIMEE" "$sock"
api() { SIMEE_SOCKET=$sock "$BENCH_SIMEE" call "$@" >/dev/null; }

# CtrlProxy: a private AutoMobile daemon starts its runner (getApple mints the session and starts
# it, the first observe reads through it); its WebSocket is the TCP port the runner's process listens on.
cp_port=""
cp_why=""
cp_start() {
  # shellcheck source=../automobile-daemon.sh
  . "$BENCH_REPO/scripts/automobile-daemon.sh"
  command -v bun >/dev/null || {
    cp_why="bun is not installed (AutoMobile runs from source with bun)"
    return 1
  }
  am_daemon_up "$am_dir" >"$BENCH_WORK/am-up.log" 2>&1 || {
    cp_why="the AutoMobile daemon didn't start: $(tail -1 "$BENCH_WORK/am-up.log")"
    return 1
  }
  bench_on_exit am_daemon_down
  local out session t0 pid
  t0=$(now)
  out=$(am getApple --udid "$udid" 2>&1)
  bench_log "ctrlproxy: AutoMobile's getApple (the runner's start) took $(since "$t0" 1) s"
  printf '%s\n' "$out" >"$BENCH_WORK/am-getapple.log"
  session=$(printf '%s\n' "$out" | grep -oE 'sessionUuid[^0-9a-f]*[0-9a-f-]{36}' | head -1 | grep -oE '[0-9a-f-]{36}')
  [ -n "$session" ] || {
    cp_why="AutoMobile's getApple minted no session ($(tail -1 "$BENCH_WORK/am-getapple.log"))"
    return 1
  }
  bench_on_exit am_release "$session"
  t0=$(now)
  am --session-uuid "$session" observe >"$BENCH_WORK/am-observe.log" 2>&1 || {
    cp_why="AutoMobile's first observe failed ($(tail -1 "$BENCH_WORK/am-observe.log"))"
    return 1
  }
  bench_log "ctrlproxy: AutoMobile's first observe (its CLI and daemon included) took $(since "$t0" 1) s"
  # The runner is an XCTest process of this simulator (its path holds the UDID) listening on
  # the host's loopback.
  for pid in $(pgrep -f "$udid"); do
    case $(ps -o command= -p "$pid") in *CtrlProxy* | *ctrlproxy* | *AutoMobile*) ;; *) continue ;; esac
    cp_port=$(lsof -nP -a -p "$pid" -iTCP -sTCP:LISTEN 2>/dev/null | awk 'NR > 1 { sub(/.*:/, "", $9); print $9; exit }')
    [ -n "$cp_port" ] && break
  done
  [ -n "$cp_port" ] || {
    cp_why="no CtrlProxy runner process of $udid listens on a TCP port"
    return 1
  }
  bench_log "ctrlproxy: the runner listens on 127.0.0.1:$cp_port"
}
if [ "$cp" = 1 ] && ! cp_start; then
  bench_log "ctrlproxy arm left out: $cp_why"
  cp=0
fi

field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# samples ARM SCENE OUTPUT KEY:MEASURE...: one bench_sample per key the output has.
samples() {
  local arm=$1 scene=$2 out=$3 pair v
  shift 3
  for pair in "$@"; do
    v=$(field "${pair%%:*}" "$out")
    [ -n "$v" ] && bench_sample "$arm" "$scene: ${pair#*:}" "$v"
  done
}
# arm NAME SCENE: one arm's calls on the screen the scene left.
arm() {
  local out
  if [ "$1" = simee ]; then
    out=$(python3 -I "$BENCH_DIR/ios-observe-call.py" simee "$sock" "$udid" "$observes" 2>"$BENCH_WORK/call.err")
  else
    out=$(python3 -I "$BENCH_DIR/ios-observe-call.py" ctrlproxy "$cp_port" "$observes" 2>"$BENCH_WORK/call.err")
  fi || {
    tail -3 "$BENCH_WORK/call.err" >&2
    bench_sample "$1" "$2: observe warm p50, ms" failed
    return 0
  }
  out=$(printf '%s' "$out" | tr '\n' ' ')
  bench_log "$1 $2: $out"
  samples "$1" "$2" "$out" "cold_ms:observe cold, ms" "warm_p50_ms:observe warm p50, ms" \
    "warm_p95_ms:observe warm p95, ms" "read_p50_ms:reader's own time p50, ms" \
    "bytes:observe reply, bytes" "windows:tree windows" "nodes:tree nodes"
}
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for scene in home list; do
    if [ "$scene" = home ]; then
      xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
      api button "{\"device\":\"$udid\",\"button\":\"home\"}" || bench_log "home: the Home button failed"
    else
      api launch "{\"device\":\"$udid\",\"bundle_id\":\"$app_id\",\"restart\":true,\"args\":[\"-autodrive\",\"1\"]}" ||
        bench_log "list: launching $app_id failed"
    fi
    sleep "$settle"
    if [ "$cp" = 1 ] && [ $((BENCH_ROUND % 2)) = 0 ]; then
      arm ctrlproxy "$scene"
      arm simee "$scene"
    else
      arm simee "$scene"
      [ "$cp" = 1 ] && arm ctrlproxy "$scene"
    fi
  done
done
xcrun simctl terminate "$udid" "$app_id" >/dev/null 2>&1
# The in-device accessibility helper outlives the run on a simulator that stays booted.
[ "$own_sim" = 1 ] || api observe_stop "{\"device\":\"$udid\"}" || bench_log "observe_stop failed"
bench_stop_pid "$SERVE_PID" 5
cp_note="AutoMobile's CtrlProxy from $am_dir ($(git -C "$am_dir" rev-parse --short HEAD 2>/dev/null)), its runner started once per run; its 'reader's own time' is its perfTiming root"
[ "$cp" = 1 ] || cp_note="no ctrlproxy arm: ${cp_why:-left out with --no-ctrlproxy}"
bench_finish "simee,ctrlproxy" "$type, $runtime, scenes home (Home button) and list (docs/research/swiftui-updates release, -autodrive 1), ${settle} s settle, $observes observes per arm and scene, one simee serve. Host wall times on the host's monotonic clock. $cp_note. The arms read different trees (simee: every window, ctrlproxy: the key window), so the times are not a like-for-like speed comparison. simee's wall time includes parsing the reply's JSON; ctrlproxy's ends at the last WebSocket frame, before parsing. Android arms: ui-observe.sh."
