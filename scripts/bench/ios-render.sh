#!/usr/bin/env bash
# What an iOS simulator's render cost depends on (#473): a four-arm comparison of the screen's
# scale (3: a stock iPhone 17, 1206 x 2622; 2: a stock @2x device type of similar points, iPhone 11,
# 828 x 1792, 47% of the pixels; a custom .simdevicetype can't be loaded on Xcode 27) against Reduce
# Motion (off, on). Per arm, per round: the settled device's CPU and memory, CPU-s per scripted
# interaction, screenshot time and frames presented.
#
#   scripts/bench/ios-render.sh [--scale3-type TYPE] [--scale2-type TYPE] [--runtime ID] [--settle S]
#                               [--idle S] [--swipes N] [--launches N] [--shots N] [--simee BIN]
#                               [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# Creates one simulator per scale and deletes both on exit. Each round, for each scale (the order
# flips every round), shuts the other one down, warm-boots this one with `simee boot` (headless),
# lets it settle --settle s (60), starts `simee serve` and runs the interactions once per Reduce
# Motion setting (the order flips every round too; the setting is `defaults write
# com.apple.Accessibility ReduceMotionEnabled` plus the
# `com.apple.accessibility.reduce.motion.status.changed` notification, run in the device, and read
# back):
#   0. --idle (30) s with Settings open and nothing driven: the process tree's CPU over the window
#      (% of a core), its `footprint` (dirty memory, shared pages once) and process count at the
#      end (lib.sh's ios_idle).
#   1. --swipes (20) swipes of the Settings list, 250 ms each, 0.5 s apart: the device's process
#      tree's CPU-s per swipe (launchd_sim and every process under it, polled every 0.5 s, so a
#      process that exits during the interaction still counts what it used), the host's
#      SimRenderServer CPU-s per swipe beside it (not in the tree),
#      and the frames the device presented per swipe (simee's `frames`, the framebuffer callback).
#   2. --launches (4) restarting launches, Settings and Safari alternating, 3 s apart: CPU-s per launch.
#   3. --shots (10) screenshots of a screen that changed (a swipe, then 0.5 s), PNG to a file: the
#      `screenshot` call's median time.
# A screenshot of an unchanged screen is a cache hit (1 to 2 ms at any size), so the screen is changed
# first. The two scales are different device models (an older identity with its own daemons): read
# the arms' differences with that in mind. Reduce Motion changes what iOS animates (on iOS 27.2 an
# app opened from the home screen cross-fades in instead of zooming, checked by eye); this script
# measures its cost, not the animation itself.
#
# Defaults: --scale3-type "iPhone 17", --scale2-type "iPhone 11", --runtime the newest iOS runtime,
# --simee this checkout's release build, --rounds 5. --quick: one round, --settle 20, --idle 10,
# 6 swipes, 2 launches, 4 screenshots.
# BENCH_BOOT_WRAP: a command each boot runs under as `$BENCH_BOOT_WRAP -- simee boot ...` (a host's
# boot gate, which waits for a slot and a low load first); unset, boots run directly.
# Judge a result with `python3 -I scripts/bench/summarize.py check <result.json>`; it enters
# docs/benchmarks.md only when that passes (docs/research/bench-protocol.md).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
BENCH_ROUNDS=5
t3="iPhone 17"
t2="iPhone 11"
runtime=""
settle=""
idle=""
swipes=""
launches=""
shots=""
while [ $# -gt 0 ]; do
  case $1 in
    --scale3-type)
      t3=$2
      shift 2
      ;;
    --scale2-type)
      t2=$2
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
    --idle)
      idle=$2
      shift 2
      ;;
    --swipes)
      swipes=$2
      shift 2
      ;;
    --launches)
      launches=$2
      shift 2
      ;;
    --shots)
      shots=$2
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
if [ "$BENCH_QUICK" = 1 ]; then
  settle=${settle:-20}
  idle=${idle:-10}
  swipes=${swipes:-6}
  launches=${launches:-2}
  shots=${shots:-4}
fi
settle=${settle:-60}
idle=${idle:-30}
swipes=${swipes:-20}
launches=${launches:-4}
shots=${shots:-10}
ios_env
runtime=${runtime:-$(ios_runtime)}
[ -n "$runtime" ] || bench_skip "no iOS simulator runtime installed"
bench_start ios-render
simee_ready
ios_create "simee-bench-render3-$$" "$t3" "$runtime"
udid3=$IOS_UDID
ios_create "simee-bench-render2-$$" "$t2" "$runtime"
udid2=$IOS_UDID
boot() {
  local wrap=()
  [ -n "${BENCH_BOOT_WRAP:-}" ] && wrap=("$BENCH_BOOT_WRAP" --)
  SIMEE_IN_PROCESS=1 ${wrap[@]+"${wrap[@]}"} "$BENCH_SIMEE" boot "$1" --timeout 600 >"$BENCH_WORK/boot.out" 2>&1 || {
    cat "$BENCH_WORK/boot.out" >&2
    return 1
  }
}
BENCH_ROUND=0
for u in "$udid3" "$udid2"; do
  boot "$u" || bench_die "simee boot $u failed"
  ios_shutdown "$u" || bench_die "$u didn't shut down"
done
bench_log "first boots done (not counted)"
sock_dir
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# set_motion UDID on|off: writes the preference in the device and posts the change notification;
# prints what a read-back says.
set_motion() {
  local v=false
  [ "$2" = on ] && v=true
  xcrun simctl spawn "$1" defaults write com.apple.Accessibility ReduceMotionEnabled -bool "$v" >/dev/null 2>&1
  xcrun simctl spawn "$1" notifyutil -p com.apple.accessibility.reduce.motion.status.changed >/dev/null 2>&1
  xcrun simctl spawn "$1" defaults read com.apple.Accessibility ReduceMotionEnabled 2>/dev/null
}
drive() {
  python3 -I - "$1" "$2" "$3" "$4" "$5" "$BENCH_WORK/shot.png" <<'EOF'
import json, socket, subprocess, sys, threading, time
sock, udid, nswipe, nlaunch, nshot, png = sys.argv[1:]
nswipe, nlaunch, nshot = int(nswipe), int(nlaunch), int(nshot)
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

def secs(t):
    v = 0.0
    for part in t.replace('-', ':').split(':'):
        v = v * 60 + float(part)
    return v

# The device's process tree (and, apart, the host's SimRenderServer): launchd_sim of this UDID and everything under it, CPU-s per pid (the
# most each was seen to have used, so one that exits keeps what it used), polled every 0.5 s.
def ps():
    out = subprocess.run(['ps', '-axo', 'pid=,ppid=,time=,command='], capture_output=True, text=True).stdout
    rows = {}
    for line in out.splitlines():
        p = line.split(None, 3)
        if len(p) == 4:
            rows[int(p[0])] = (int(p[1]), secs(p[2]), p[3])
    return rows
rows = ps()
roots = [p for p, (_, _, c) in rows.items() if 'launchd_sim' in c and udid in c]
if not roots:
    sys.exit('no launchd_sim for ' + udid)
cpu = {}
render = set()
lock = threading.Lock()
stop = threading.Event()
def poll():
    while not stop.is_set():
        rs = ps()
        tree = set(roots)
        grew = True
        while grew:
            grew = False
            for p, (pp, _, _) in rs.items():
                if pp in tree and p not in tree:
                    tree.add(p)
                    grew = True
        with lock:
            for p in tree:
                if p not in rs:
                    continue
                cpu[p] = max(cpu.get(p, 0.0), rs[p][1])
            # SimRenderServer is the host's XPC service, not under launchd_sim: the host's own.
            for p, (_, t, c) in rs.items():
                if 'SimRenderServer' in c:
                    render.add(p)
                    cpu[p] = max(cpu.get(p, 0.0), t)
        stop.wait(0.5)
th = threading.Thread(target=poll, daemon=True)
th.start()
def total():
    time.sleep(0.6)
    with lock:
        return sum(v for p, v in cpu.items() if p not in render), sum(cpu[p] for p in render)

screen = call('screen')
w, h = screen['width'], screen['height']
x, low, high = w // 2, h * 70 // 100, h * 30 // 100
SETTINGS, SAFARI = 'com.apple.Preferences', 'com.apple.mobilesafari'
def swipe(i):
    a, b = (low, high) if i % 2 == 0 else (high, low)
    call('swipe', x1=x, y1=a, x2=x, y2=b, duration_ms=250)
    time.sleep(0.5)

call('frames', window_s=1)  # starts the device's monitor
call('button', button='home')
time.sleep(1)
call('launch', bundle_id=SETTINGS, restart=True)
time.sleep(3)
c0, r0 = total()
frames = 0
last = time.monotonic()
for i in range(nswipe):
    swipe(i)
    now = time.monotonic()
    frames += call('frames', window_s=min(10, now - last))['frames']
    last = now
c1, r1 = total()
for i in range(nlaunch):
    call('launch', bundle_id=(SAFARI if i % 2 else SETTINGS), restart=True)
    time.sleep(3)
c2, _ = total()
call('launch', bundle_id=SETTINGS, restart=True)
time.sleep(3)
ms = []
for i in range(nshot):
    swipe(i)
    t = time.monotonic()
    call('screenshot', path=png)
    ms.append((time.monotonic() - t) * 1000)
stop.set()
ms.sort()
mid = ms[len(ms) // 2] if len(ms) % 2 else (ms[len(ms) // 2 - 1] + ms[len(ms) // 2]) / 2
print(f'screen={w}x{h} cpu_swipe={(c1 - c0) / nswipe:.3f} render_swipe={(r1 - r0) / nswipe:.3f} '
      f'cpu_launch={(c2 - c1) / nlaunch:.3f} frames_swipe={frames / nswipe:.2f} shot_ms={mid:.1f}')
EOF
}
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  if [ $((BENCH_ROUND % 2)) = 1 ]; then
    scales="3 2"
    motions="off on"
  else
    scales="2 3"
    motions="on off"
  fi
  for scale in $scales; do
    if [ "$scale" = 3 ]; then
      udid=$udid3
      other=$udid2
    else
      udid=$udid2
      other=$udid3
    fi
    ios_shutdown "$other" || bench_die "$other didn't shut down"
    ios_shutdown "$udid" || bench_die "$udid didn't shut down"
    if ! boot "$udid"; then
      for m in $motions; do bench_sample "s$scale-motion-$m" "CPU-s per swipe" "no-boot"; done
      continue
    fi
    sleep "$settle"
    sock="$SOCK_DIR/s.sock"
    rm -f "$sock"
    serve_start "$BENCH_SIMEE" "$sock"
    # The first pass after a boot pays first-use work (7 CPU-s for a few swipes): not counted.
    drive "$sock" "$udid" 4 1 1 >/dev/null 2>&1
    for m in $motions; do
      arm="s$scale-motion-$m"
      readback=$(set_motion "$udid" "$m")
      bench_log "$arm: ReduceMotionEnabled reads back as '${readback:-nothing}'"
      sleep 10
      if read -r pct fp n < <(ios_idle "$udid" "$idle"); then
        bench_log "$arm: idle cpu_pct=$pct footprint_mb=$fp processes=$n"
        bench_sample "$arm" "CPU idle over $idle s, % of a core" "$pct"
        bench_sample "$arm" "footprint idle, MB" "$fp"
        bench_sample "$arm" "processes idle" "$n"
      else
        bench_sample "$arm" "CPU idle over $idle s, % of a core" "no-launchd_sim"
      fi
      line=$(drive "$sock" "$udid" "$swipes" "$launches" "$shots") || line=""
      bench_log "$arm: $line"
      if [ -z "$line" ]; then
        bench_sample "$arm" "CPU-s per swipe" "no-run"
        continue
      fi
      bench_sample "$arm" "CPU-s per swipe" "$(field cpu_swipe "$line")"
      bench_sample "$arm" "SimRenderServer CPU-s per swipe" "$(field render_swipe "$line")"
      bench_sample "$arm" "CPU-s per app launch" "$(field cpu_launch "$line")"
      bench_sample "$arm" "frames presented per swipe" "$(field frames_swipe "$line")"
      bench_sample "$arm" "screenshot of a changed screen, ms" "$(field shot_ms "$line")"
    done
    bench_stop_pid "$SERVE_PID"
  done
done
bench_finish "s3-motion-off,s3-motion-on,s2-motion-off,s2-motion-on" "s3 = $t3 (@3), s2 = $t2 (@2, a different device model), $runtime, warm boots with simee boot, ${settle} s settle; idle CPU and footprint of the process tree over ${idle} s with Settings open; ${swipes} Settings swipes, ${launches} restarting launches, ${shots} screenshots of a changed screen per arm; CPU-s from ps over the device's process tree polled every 0.5 s (a process that starts and exits between polls is undercounted); Reduce Motion is the ReduceMotionEnabled preference plus its notification, read back; on iOS 27.2 it turns the app-open zoom into a cross-fade (checked by eye), and this measures its cost, not the animation."
