#!/usr/bin/env bash
# Android screenshots as commands, one process per call: `simee screenshot` against emu (forwarded
# to `simee serve`, and in its own process) and `adb exec-out screencap -p`, stock's way, against
# emu and against the SDK emulator. ios-command.sh's method on Android.
#
#   scripts/bench/android-command.sh [--image DIR] [--arms "emu stock"] [--calls N] [--settle S]
#                                    [--port N] [--simee BIN] [--rounds N] [--quick] [--out DIR]
#
# One AVD (1080x2400@420, 4 vCPUs, 2 GB), deleted at the end. Every arm boots it once uncounted
# (first-boot work isn't a screenshot). Each round then warm-boots it under every arm in turn
# (order alternating), lets it settle --settle s (30), runs one uncounted call of each command,
# then --calls (3) of each in turn, each a new process timed from spawn to exit with the PNG
# written to a file:
#   emu    `simee screenshot <avd> f.png` with SIMEE_SOCKET (forwarded to this run's
#          `simee serve`, SIMEE_REQUIRE_SERVER=1), the same with SIMEE_IN_PROCESS=1, and
#          `adb -s emulator-<port> exec-out screencap -p > f.png`
#   stock  `adb -s emulator-<port> exec-out screencap -p > f.png` (simee reads emu's display
#          socket, which the SDK emulator doesn't have), started with -no-snapshot-load
#
# Defaults: --image system-images/android-36/google_apis/arm64-v8a, --port 5724, --simee and emu
# this checkout's release builds. --quick: one round, 1 call, --settle 15.
# Reproduces docs/benchmarks.md "Screenshot as a command, Android".
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/google_apis/arm64-v8a
arms="emu stock"
calls=3
settle=""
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
  settle=${settle:-15}
}
settle=${settle:-30}
lcd=1080x2400@420
android_env
export ANDROID_HOME
image_dir "$image"
case " $arms " in *" stock "*) stock_ready ;; *) ;; esac
bench_refuse_protected_port "$port"
android_port "$port"
read -r -a arm_list <<<"$arms"
for arm in "${arm_list[@]}"; do
  case $arm in emu | stock) ;; *) bench_die "--arms takes emu and stock, not $arm" ;; esac
done
bench_start android-command
emu_ready
case " $arms " in *" emu "*) simee_ready ;; *) ;; esac
extra() { [ "$1" = stock ] && echo -no-snapshot-load; }
avd="bench-command-$$"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd "$lcd"
BENCH_ROUND=0
for arm in "${arm_list[@]}"; do
  # shellcheck disable=SC2046
  android_boot "$arm" "$avd" "$port" "$BENCH_WORK/first-$arm.log" $(extra "$arm") && bench_log "$arm first boot ${BOOT_S}s (not counted)"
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
    if ! android_boot "$arm" "$avd" "$port" "$BENCH_WORK/boot-$BENCH_ROUND-$arm.log" $(extra "$arm"); then
      bench_sample "$([ "$arm" = stock ] && echo "SDK emulator: adb screencap" || echo "simee via simee serve")" "screenshot, ms" "no-boot"
      android_stop "$BOOT_PID" "$port"
      continue
    fi
    sleep "$settle"
    sock=""
    if [ "$arm" = emu ]; then
      sock="$SOCK_DIR/s.sock"
      rm -f "$sock"
      serve_start "$BENCH_SIMEE" "$sock"
    fi
    python3 -I - "$BENCH_ROUND" "$calls" "$arm" "$BENCH_SIMEE" "$sock" "$avd" "$BENCH_ADB" "emulator-$port" "$png" >>"$BENCH_SAMPLES" <<'EOF'
import os, subprocess, sys, time
rnd, calls, arm, simee, sock, avd, adb, serial, png = sys.argv[1], int(sys.argv[2]), *sys.argv[3:]
base = {k: v for k, v in os.environ.items() if not k.startswith('SIMEE_')}
screencap = [adb, '-s', serial, 'exec-out', 'screencap', '-p']
if arm == 'emu':
    served = dict(base, SIMEE_SOCKET=sock, SIMEE_REQUIRE_SERVER='1')
    alone = dict(base, SIMEE_IN_PROCESS='1')
    arms = [
        ('simee via simee serve', served, [simee, 'screenshot', avd, png], False),
        ('simee in its own process', alone, [simee, 'screenshot', avd, png], False),
        ('emu: adb screencap', base, screencap, True),
    ]
else:
    arms = [('SDK emulator: adb screencap', base, screencap, True)]

def run(env, argv, to_file):
    if os.path.exists(png):
        os.unlink(png)
    t = time.perf_counter()
    if to_file:
        with open(png, 'wb') as f:
            r = subprocess.run(argv, env=env, stdout=f, stderr=subprocess.PIPE)
    else:
        r = subprocess.run(argv, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    ms = (time.perf_counter() - t) * 1000
    ok = r.returncode == 0 and os.path.getsize(png) > 1000 if os.path.exists(png) else False
    if not ok:
        print(f'{argv[0]} {argv[1:]}: exit {r.returncode}: {r.stderr.decode().strip()}', file=sys.stderr)
    return ms, ok

# One uncounted call of each warms the server's per-device worker and adb's connection.
for _, env, argv, to_file in arms:
    run(env, argv, to_file)
for _ in range(calls):
    for name, env, argv, to_file in arms:
        ms, ok = run(env, argv, to_file)
        print(f'{rnd}\t{name}\tscreenshot, ms\t{f"{ms:.1f}" if ok else "failed"}\t{os.getloadavg()[0]:.2f}')
EOF
    [ -n "$sock" ] && bench_stop_pid "$SERVE_PID"
    android_stop "$BOOT_PID" "$port"
    bench_log "round $BENCH_ROUND $arm done"
  done
done
bench_finish "simee via simee serve,simee in its own process,emu: adb screencap,SDK emulator: adb screencap" \
  "One AVD ($lcd), image $IMAGE_DIR (AVD created ${AVD_MODE:-fresh}), warm boots, ${settle} s settle; each call a new process, timed spawn to exit, the PNG written to a file."
