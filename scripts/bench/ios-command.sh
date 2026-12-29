#!/usr/bin/env bash
# iOS commands, one process per call: a screenshot and a tap through `simee` forwarded to
# `simee serve`, `simee` in its own process, and `simctl io screenshot`.
#
#   scripts/bench/ios-command.sh [--device-type TYPE] [--runtime ID] [--calls N] [--simee BIN]
#                                [--idle-calls N] [--settle S] [--rounds N] [--quick] [--out DIR]
#
# Creates a simulator, boots it (`simctl bootstatus -b`, headless), waits --settle s (120) for it to
# quieten, starts its own `simee serve` on a private socket, runs one round that isn't recorded, and
# then each of 5 rounds runs every arm --calls times (60) in turn, each call a new process timed
# from spawn to exit. The run is noisy when a measure's calls scatter, or its rounds differ, by more
# than its budget (docs/research/bench-protocol.md "Many calls in one round"):
#   screenshot  `simee screenshot <udid> f.png` with SIMEE_SOCKET (forwarded to the server,
#               SIMEE_REQUIRE_SERVER=1), the same with SIMEE_IN_PROCESS=1, and
#               `xcrun simctl io <udid> screenshot f.png`
#   half-scale JPEG  simee's two again as `simee screenshot <udid> f.jpg --scale 0.5` (simctl can't
#               scale); each picture's size in KB is recorded too
#   after a change  simee's two pictures through the server again, the clock in the status bar set to
#               another minute before each: the server keeps the last picture of a screen that has
#               not changed, so the rows above don't encode one there
#   tap         `simee tap <udid> 600 2500` forwarded and in-process (simctl has no tap); on an
#               iPhone 17 that point is the gap between the dock's icons, so nothing changes
#   after 1 s idle  the screenshot every way and the tap both ways again, --idle-calls times (12) at
#               the end of each round, each after a second of sleep: how an agent calls that thinks
#               between its steps. When one arm's calls scatter too much, the measure is given as a
#               range for every arm (BENCH_OR_RANGE)
# Before every other call the script keeps its core busy for 50 ms (half a second after a change), the same
# for every arm: a call after an idle moment can take 10 to 20 ms more.
# Then stops the server and deletes the device.
#
# Defaults: --device-type "iPhone 17", --runtime the newest iOS runtime. About 25 minutes. --quick:
# one round, 1 call of each, a 10 s wait.
# Reproduces docs/benchmarks.md "iOS: simee against simctl" (one screenshot as a command) and
# docs/farm.md "Forwarding to simee serve".
set -uo pipefail
. "$(dirname "$0")/lib.sh"
type="iPhone 17"
runtime=""
calls=60
idle_calls=12
settle=120
BENCH_ROUNDS=5
BENCH_ROUND_RANGE=1
BENCH_OR_RANGE='* after 1 s idle, *'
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
    --calls)
      calls=$2
      shift 2
      ;;
    --idle-calls)
      idle_calls=$2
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
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 1 ] && {
  calls=1
  idle_calls=1
  settle=10
}
ios_env
runtime=${runtime:-$(ios_runtime)}
[ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
bench_start ios-command
simee_ready
ios_create "simee-bench-command-$$" "$type" "$runtime"
udid=$IOS_UDID
xcrun simctl bootstatus "$udid" -b >/dev/null || bench_die "simctl boot $udid failed"
sleep "$settle"
sock_dir
serve_start "$BENCH_SIMEE" "$SOCK_DIR/s.sock"
png="$BENCH_WORK/shot.png"
# Round 0 is a whole round that isn't recorded: it warms the server and each tool (the server's
# per-device worker, the HID client), and the first round after a boot was the slowest in most runs.
for BENCH_ROUND in 0 $(seq 1 "$BENCH_ROUNDS"); do
  [ "$BENCH_ROUND" = 0 ] && out=/dev/null || out=$BENCH_SAMPLES
  python3 -I - "$BENCH_ROUND" "$calls" "$BENCH_SIMEE" "$SOCK_DIR/s.sock" "$udid" "$png" "$([ "$BENCH_ROUND" = 0 ] && echo 0 || echo "$idle_calls")" >>"$out" <<'EOF' || bench_die "round $BENCH_ROUND broke off: the run has no result"
import os, subprocess, sys, time
rnd, calls, simee, sock, udid, png, idle_calls = sys.argv[1], int(sys.argv[2]), *sys.argv[3:]
jpg = png[:-3] + 'jpg'
half = [simee, 'screenshot', udid, jpg, '--scale', '0.5']
# The rest of the environment stays as serve_start's server has it: a server answers only a client with the same one.
base = {k: v for k, v in os.environ.items() if k not in ('SIMEE_SOCKET', 'SIMEE_REQUIRE_SERVER', 'SIMEE_IN_PROCESS')}
served = dict(base, SIMEE_SOCKET=sock, SIMEE_REQUIRE_SERVER='1')
alone = dict(base, SIMEE_IN_PROCESS='1')
arms = [
    ('simee via simee serve', 'screenshot, ms', served, [simee, 'screenshot', udid, png]),
    ('simee in its own process', 'screenshot, ms', alone, [simee, 'screenshot', udid, png]),
    ('simctl', 'screenshot, ms', base, ['xcrun', 'simctl', 'io', udid, 'screenshot', png]),
    ('simee via simee serve', 'half-scale JPEG, ms', served, half),
    ('simee in its own process', 'half-scale JPEG, ms', alone, half),
    ('simee via simee serve', 'screenshot after a change, ms', served, [simee, 'screenshot', udid, png]),
    ('simee via simee serve', 'half-scale JPEG after a change, ms', served, half),
    ('simee via simee serve', 'tap, ms', served, [simee, 'tap', udid, '600', '2500']),
    ('simee in its own process', 'tap, ms', alone, [simee, 'tap', udid, '600', '2500']),
]

def busy(seconds):
    """Waits without letting this core idle. After an idle moment (a pause, or simctl, which mostly
    waits) a call of 10 to 25 ms took up to twice as long for minutes at a time, then didn't again."""
    until = time.perf_counter() + seconds
    while time.perf_counter() < until:
        pass


# The same commands after a second in which this script does nothing.
IDLE = ' after 1 s idle, ms'
idle = [(arm, metric[:-4] + IDLE, env, argv) for arm, metric, env, argv in arms if metric in ('screenshot, ms', 'tap, ms')]
minute = 0
for turn in [arms] * calls + [idle] * int(idle_calls):
    for arm, metric, env, argv in turn:
        picture = argv[3] if argv[1] == 'screenshot' else png if arm == 'simctl' else None
        if 'after a change' in metric:
            minute += 1
            # 9:01 to 9:59 in turn: simctl refuses 9:00 ("Invalid, non-ISO date/time string", Xcode 27.2).
            clock = f'9:{1 + (int(rnd) * 2 * calls + minute) % 59:02}'
            subprocess.run(['xcrun', 'simctl', 'status_bar', udid, 'override', '--time', clock], check=True, timeout=60)
            busy(0.5)  # for the picture to change
        if picture and os.path.exists(picture):
            os.unlink(picture)
        if metric.endswith(IDLE):
            time.sleep(1)
        else:
            busy(0.05)
        t = time.perf_counter()
        r = subprocess.run(argv, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=60)
        ms = (time.perf_counter() - t) * 1000
        value = f'{ms:.1f}' if r.returncode == 0 else 'failed'
        if r.returncode:
            print(f'{arm} {argv[1]}: {r.stderr.decode().strip()}', file=sys.stderr)
        print(f'{rnd}\t{arm}\t{metric}\t{value}\t{os.getloadavg()[0]:.2f}')
        if picture and os.path.exists(picture) and ' after ' not in metric:
            print(f'{rnd}\t{arm}\t{metric[:-2]}KB\t{os.path.getsize(picture) / 1000:.0f}\t{os.getloadavg()[0]:.2f}')
EOF
  bench_log "round $BENCH_ROUND done"
done
bench_finish "simee via simee serve,simee in its own process,simctl" "$type, $runtime, booted headless; ${settle} s settle and an unrecorded round first; ${calls} calls a round (${idle_calls} after 1 s idle), each a new process, timed spawn to exit."
