#!/usr/bin/env bash
# iOS frame pacing under home-screen swipes: android-frames.sh's swipes and jank definition on an
# iOS simulator booted by simee.
#
#   scripts/bench/ios-frames.sh [--device-type TYPE] [--runtime ID] [--settle S] [--runs N]
#                               [--simee BIN] [--rounds N] [--quick] [--out DIR]
#
# Creates a simulator and boots it once uncounted (`simee boot`, headless; first-boot work isn't
# frame pacing). Each round then shuts it down, warm-boots it with `simee boot`, lets it settle
# --settle s (60), starts this run's `simee serve` and runs the swipes --runs times (1): the home
# button, then 10 swipes up and down at the screen's middle column, 85% to 25% of its height and
# back, 250 ms each with 1 s after each (scripts/android-jank.sh's pattern; on the home screen the
# downward swipe opens Spotlight and the upward one closes it). Deleted at the end.
#
# How frames are counted: simee's always-on frame monitor (the `frames` method, #665), which
# stamps every call of the device framebuffer's frame callback on the host, so every frame the
# device presented, the whole screen's, not one app's. It is read after each swipe over the time
# since the last read. A janky frame is a long frame: an interval over 1.5 vsyncs (25 ms at 60 Hz)
# while the screen kept changing, which is a frame that missed its deadline, gfxinfo's "Janky
# frames" on Android. Janky frames (%) is long frames over the frames the swipes presented: every
# frame presented, less the still screen's own ticks (iOS 26.5's callback ticks 10 times a second
# on a still screen; the rate is read over 5 s before the swipes) over the time outside animations.
# Simulator.app has no counterpart: Xcode 27 ships none, and its DeviceHub exposes no frame stats.
#
# Defaults: --device-type "iPhone 17", --runtime the newest iOS runtime, --simee this checkout's
# release build. --quick: one round, --settle 20.
# Reproduces docs/benchmarks.md "Frame pacing", iOS.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
type="iPhone 17"
runtime=""
settle=""
runs=1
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
    --settle)
      settle=$2
      shift 2
      ;;
    --runs)
      runs=$2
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
[ "$BENCH_QUICK" = 1 ] && settle=${settle:-20}
settle=${settle:-60}
ios_env
runtime=${runtime:-$(ios_runtime)}
[ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
bench_start ios-frames
simee_ready
ios_create "simee-bench-frames-$$" "$type" "$runtime"
udid=$IOS_UDID
boot() {
  SIMEE_IN_PROCESS=1 "$BENCH_SIMEE" boot "$udid" --timeout 600 >"$BENCH_WORK/boot.out" 2>&1 || {
    cat "$BENCH_WORK/boot.out" >&2
    return 1
  }
}
BENCH_ROUND=0
boot || bench_die "simee boot $udid failed"
bench_log "first boot done (not counted)"
sock_dir
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  ios_shutdown "$udid" || bench_die "$udid didn't shut down"
  if ! boot; then
    bench_sample simee "janky frames, %" "no-boot"
    continue
  fi
  sleep "$settle"
  sock="$SOCK_DIR/s.sock"
  rm -f "$sock"
  serve_start "$BENCH_SIMEE" "$sock"
  for _ in $(seq 1 "$runs"); do
    line=$(
      python3 -I - "$sock" "$udid" <<'EOF'
import json, socket, sys, time
sock, udid = sys.argv[1:]
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.connect(sock)
f = s.makefile('rwb')
n = 0
def call(method, **params):
    global n
    n += 1
    f.write(json.dumps({'id': n, 'method': method, 'params': dict(device=udid, **params)}).encode() + b'\n')
    f.flush()
    r = json.loads(f.readline())
    if not r.get('ok'):
        sys.exit(f'{method}: {r.get("error")}')
    return r['result']
call('frames', window_s=1)  # starts the device's monitor
call('button', button='home')
screen = call('screen')
w, h = screen['width'], screen['height']
x, low, high = w // 2, h * 85 // 100, h * 25 // 100
# The still screen's own frames (iOS 26.5's callback ticks 10 times a second): 5 s untouched.
time.sleep(7)
still = call('frames', window_s=5)
still_fps = still['frames'] / still['window_s'] if still['window_s'] else 0
frames = long = 0
idle_s = 0.0
p95 = []
last = time.monotonic()
for _ in range(10):
    for a, b in ((low, high), (high, low)):
        call('swipe', x1=x, y1=a, x2=x, y2=b, duration_ms=250)
        time.sleep(1)
        now = time.monotonic()
        r = call('frames', window_s=min(10, now - last))
        last = now
        frames += r['frames']
        long += r['long']
        idle_s += r['idle_s']
        if r.get('interval_p95_ms') is not None:
            p95.append(r['interval_p95_ms'])
# Frames of the swipes: those presented, less the still screen's ticks over the time outside them.
moving = max(1, round(frames - still_fps * idle_s))
p95.sort()
mid = p95[len(p95) // 2] if p95 else ''
print(f'screen={w}x{h} frames={frames} moving={moving} still_fps={still_fps:.1f} long={long} '
      f'janky_pct={100 * long / moving:.2f} interval_p95_ms={mid}')
EOF
    )
    bench_log "simee: $line"
    bench_sample simee "janky frames, %" "$(field janky_pct "$line")"
    bench_sample simee "long frames (janky)" "$(field long "$line")"
    bench_sample simee "frames presented during the swipes" "$(field moving "$line")"
    bench_sample simee "still screen, fps" "$(field still_fps "$line")"
    bench_sample simee "frame interval p95, ms (median of the swipes)" "$(field interval_p95_ms "$line")"
  done
  bench_stop_pid "$SERVE_PID"
done
bench_finish "simee" "$type, $runtime, warm boots with simee boot, ${settle} s settle; frames counted by the framebuffer's frame callback (simee frames), janky = an interval over 1.5 vsyncs inside an animation."
