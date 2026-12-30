#!/usr/bin/env bash
# Android screenshots as commands, one process per call: `simee screenshot` against emu (forwarded
# to `simee serve`, and in its own process) and `adb exec-out screencap -p`, stock's way, against
# emu and against the SDK emulator. ios-command.sh's method on Android.
#
#   scripts/bench/android-command.sh [--image DIR] [--arms "emu stock stock-gpu"] [--calls N] [--settle S]
#                                    [--idle-calls N] [--warm-up N] [--port N] [--simee BIN] [--rounds N] [--quick] [--out DIR]
#
# One AVD (1080x2400@420, 4 vCPUs, 2 GB), deleted at the end. Every arm boots it once uncounted
# (first-boot work isn't a screenshot). Each round then warm-boots it under every arm in turn
# (order alternating), lets it settle --settle s (60), runs --warm-up uncounted calls of each command
# (20), then --calls (60) of each in turn, each a new process timed from spawn to exit with the PNG
# written to a file. The run is noisy when a measure's calls scatter, or its
# 5 rounds differ, by more than its budget (docs/research/bench-protocol.md "Many calls in
# one round"):
#   emu    `simee screenshot <avd> f.png` with SIMEE_SOCKET (forwarded to this run's
#          `simee serve`, SIMEE_REQUIRE_SERVER=1), the same with SIMEE_IN_PROCESS=1, and
#          `adb -s emulator-<port> exec-out screencap -p > f.png`; simee's two again as
#          `simee screenshot <avd> f.jpg --scale 0.5` (screencap can't scale)
#   stock  `adb -s emulator-<port> exec-out screencap -p > f.png` (simee reads emu's display
#          socket, which the SDK emulator doesn't have), started with -no-snapshot-load and no -gpu
#          (on a Mac it then draws on the CPU)
#   stock-gpu  the same with -gpu host, on an AVD of its own
# Default: "emu stock stock-gpu" on a Mac, "emu stock" elsewhere. The result names the renderer each arm ran.
#
# At the end of each round every full-size screenshot runs --idle-calls times (12) more, each after a
# second of sleep: how an agent calls that thinks between its steps. When one arm's calls scatter too
# much, the measure is given as a range for every arm (BENCH_OR_RANGE).
#
# Each picture's size in KB is recorded too.
#
# Defaults: --image system-images/android-36/google_apis/arm64-v8a, --port 5724, --simee and emu
# this checkout's release builds. --quick: one round, 1 call of each after 1
# uncounted, --settle 15.
# Reproduces docs/benchmarks.md "Screenshot as a command, Android".
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/google_apis/arm64-v8a
arms=$(android_arms)
calls=60
idle_calls=12
warm_up=20
settle=""
BENCH_ROUNDS=5
BENCH_ROUND_RANGE=1
BENCH_OR_RANGE='* after 1 s idle, *'
port=5724
while [ $# -gt 0 ]; do
  case $1 in
    --image)
      image=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --calls)
      calls=$2
      shift 2
      ;;
    --settle)
      settle=$2
      shift 2
      ;;
    --idle-calls)
      idle_calls=$2
      shift 2
      ;;
    --warm-up)
      warm_up=$2
      shift 2
      ;;
    --port)
      port=$2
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
  warm_up=1
  settle=${settle:-15}
}
settle=${settle:-60}
lcd=1080x2400@420
android_env
export ANDROID_HOME
image_dir "$image"
arms_ready "$arms"
bench_refuse_protected_port "$port"
android_port "$port"
read -r -a arm_list <<<"$arms"
for arm in "${arm_list[@]}"; do
  case $arm in emu | stock | stock-gpu) ;; *) bench_die "--arms takes emu, stock and stock-gpu, not $arm" ;; esac
done
bench_start android-command
emu_ready
case " $arms " in *" emu "*) simee_ready ;; *) ;; esac
extra() { [ "$1" != emu ] && echo -no-snapshot-load; }
avd="bench-command-$$"
for a in $(arm_avds "$avd" "$arms"); do avd_create "$a" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd "$lcd"; done
BENCH_ROUND=0
for arm in "${arm_list[@]}"; do
  # shellcheck disable=SC2046
  android_boot "$arm" "$(arm_avd "$avd" "$arms" "$arm")" "$port" "$BENCH_WORK/first-$arm.log" $(extra "$arm") && bench_log "$arm first boot ${BOOT_S}s (not counted)"
  android_stop "$BOOT_PID" "$port"
done
sock_dir
png="$BENCH_WORK/shot.png"

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  order=("${arm_list[@]}")
  if [ $((BENCH_ROUND % 2)) = 0 ]; then
    order=()
    for ((i = ${#arm_list[@]} - 1; i >= 0; i--)); do order+=("${arm_list[i]}"); done
  fi
  for arm in "${order[@]}"; do
    # shellcheck disable=SC2046
    if ! android_boot "$arm" "$(arm_avd "$avd" "$arms" "$arm")" "$port" "$BENCH_WORK/boot-$BENCH_ROUND-$arm.log" $(extra "$arm"); then
      bench_sample "$([ "$arm" = emu ] && echo "simee via simee serve" || echo "$(arm_label "$arm"): adb screencap")" "screenshot, ms" "no-boot"
      android_stop "$BOOT_PID" "$port"
      continue
    fi
    bench_renderer "$(arm_label "$arm")" "$BENCH_WORK/boot-$BENCH_ROUND-$arm.log"
    sleep "$settle"
    sock=""
    if [ "$arm" = emu ]; then
      sock="$SOCK_DIR/s.sock"
      rm -f "$sock"
      serve_start "$BENCH_SIMEE" "$sock"
    fi
    python3 -I - "$BENCH_ROUND" "$calls" "$arm" "$BENCH_SIMEE" "$sock" "$avd" "$BENCH_ADB" "emulator-$port" "$png" "$(arm_label "$arm")" "$warm_up" "$idle_calls" >>"$BENCH_SAMPLES" <<'EOF' || bench_die "round $BENCH_ROUND broke off: the run has no result"
import os, subprocess, sys, time
rnd, calls, arm, simee, sock, avd, adb, serial, png, label, warm_up, idle_calls = sys.argv[1], int(sys.argv[2]), *sys.argv[3:]
jpg = png[:-3] + 'jpg'
half = [simee, 'screenshot', avd, jpg, '--scale', '0.5']
# The rest of the environment stays as serve_start's server has it: a server answers only a client with the same one.
base = {k: v for k, v in os.environ.items() if k not in ('SIMEE_SOCKET', 'SIMEE_REQUIRE_SERVER', 'SIMEE_IN_PROCESS')}
screencap = [adb, '-s', serial, 'exec-out', 'screencap', '-p']
if arm == 'emu':
    served = dict(base, SIMEE_SOCKET=sock, SIMEE_REQUIRE_SERVER='1')
    alone = dict(base, SIMEE_IN_PROCESS='1')
    arms = [
        ('simee via simee serve', 'screenshot', served, [simee, 'screenshot', avd, png], png),
        ('simee in its own process', 'screenshot', alone, [simee, 'screenshot', avd, png], png),
        ('emu: adb screencap', 'screenshot', base, screencap, None),
        ('simee via simee serve', 'half-scale JPEG', served, half, jpg),
        ('simee in its own process', 'half-scale JPEG', alone, half, jpg),
    ]
else:
    arms = [(f'{label}: adb screencap', 'screenshot', base, screencap, None)]

# `written`: the file the command writes itself; None for one that prints the PNG.
def run(env, argv, written, idle=False):
    out = written or png
    if os.path.exists(out):
        os.unlink(out)
    # Without letting this core idle, unless that is what is measured: a call after an idle moment can take 10 to 20 ms more.
    until = time.perf_counter() + 0.05
    while not idle and time.perf_counter() < until:
        pass
    if idle:
        time.sleep(1)
    t = time.perf_counter()
    if written is None:
        with open(out, 'wb') as f:
            r = subprocess.run(argv, env=env, stdout=f, stderr=subprocess.PIPE, timeout=60)
    else:
        r = subprocess.run(argv, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=60)
    ms = (time.perf_counter() - t) * 1000
    size = os.path.getsize(out) if os.path.exists(out) else 0
    ok = r.returncode == 0 and size > 1000
    if not ok:
        print(f'{argv[0]} {argv[1:]}: exit {r.returncode}: {r.stderr.decode().strip()}', file=sys.stderr)
    return ms, size, ok

# Uncounted calls warm the server's per-device worker and adb's connection, and let the boot settle.
for _ in range(int(warm_up)):
    for _, _, env, argv, written in arms:
        run(env, argv, written)
for _ in range(calls):
    for name, metric, env, argv, written in arms:
        ms, size, ok = run(env, argv, written)
        print(f'{rnd}\t{name}\t{metric}, ms\t{f"{ms:.1f}" if ok else "failed"}\t{os.getloadavg()[0]:.2f}')
        if ok:
            print(f'{rnd}\t{name}\t{metric}, KB\t{size / 1000:.0f}\t{os.getloadavg()[0]:.2f}')
for _ in range(int(idle_calls)):
    for name, metric, env, argv, written in arms:
        if metric == 'screenshot':
            ms, _, ok = run(env, argv, written, idle=True)
            print(f'{rnd}\t{name}\t{metric} after 1 s idle, ms\t{f"{ms:.1f}" if ok else "failed"}\t{os.getloadavg()[0]:.2f}')
EOF
    [ -n "$sock" ] && bench_stop_pid "$SERVE_PID"
    android_stop "$BOOT_PID" "$port"
    bench_log "round $BENCH_ROUND $arm done"
  done
done
bench_finish "simee via simee serve,simee in its own process,emu: adb screencap,SDK emulator: adb screencap,SDK emulator (-gpu host): adb screencap" \
  "One AVD ($lcd), image $IMAGE_DIR (AVD created ${AVD_MODE:-fresh}), warm boots, ${settle} s settle and ${warm_up} uncounted calls; ${calls} calls a round (${idle_calls} after 1 s idle), each a new process, timed spawn to exit, the picture written to a file."
