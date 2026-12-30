#!/usr/bin/env python3
"""`wait_idle {criterion: jank}` against the default `frames` on Android: how long each takes, and whether it waits for the end.

    python3 -I scripts/bench/android-idle-criteria.py --device AVD --serial emulator-PORT
        [--backend stock|native] [--calls N] [--rounds N] [--simee BIN] [--quick] [--no-quiet-gate] [--out DIR]

Runs against a booted Android device you name (it creates, boots and deletes nothing). The test app
is built in a temporary directory from scripts/bench/android-idle-app/ with the SDK's own tools
(build.sh; no downloads) and uninstalled at the end. Each criterion gets its own release `simee serve`
of this checkout per round, the order alternating by round, on the same app and screen:

  idle, first call    a fresh server's first `wait_idle`, nothing moving
  idle                --calls more (default 10), nothing moving
  after a tap         a tap starts 800 ms of movement; `wait_idle` is sent once the tap is answered
  after a scroll      a swipe flings a list; `wait_idle` is sent once the swipe is answered

Each is timed from request to answer over one open connection, a median over the calls of a round;
the table gives the median over rounds. "answered while moving" is the share of the calls after a tap
that came back more than 100 ms before the movement's end: `frames` waits for the last frame, `jank`
(AutoMobile's rule) only for frames that are on time. simee's own wait for the first frame after an
input (`after_input`) stays at its default; `jank` has none.
"""
import argparse, importlib.util, os, shutil, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.dont_write_bytecode = True  # no __pycache__ beside the scripts


def load(name):
    spec = importlib.util.spec_from_file_location(name.replace('-', '_'), os.path.join(HERE, f'{name}.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


# Its server, connection, adb and cleanup at exit; summarize.py comes with it.
life = load('android-lifecycle')
summarize, log = life.summarize, life.log

PACKAGE = 'dev.simee.idlebench'
CRITERIA = ['frames', 'jank']
# The app's Main.MOVES_MS.
MOVES_MS = 800
EARLY_MS = 100


def build_app(workdir):
    out = os.path.join(workdir, 'app')
    os.makedirs(out)
    r = subprocess.run(['bash', os.path.join(HERE, 'android-idle-app', 'build.sh'), out], capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f'building the test app: {r.stderr.strip()}')
    return r.stdout.strip().splitlines()[-1]


def screen(serial):
    """The display's width and height in pixels: an override's, when one is set."""
    return tuple(int(n) for n in life.adb(serial, 'shell', 'wm', 'size').strip().split()[-1].split('x'))


def timed(call):
    t = time.perf_counter()
    call()
    return (time.perf_counter() - t) * 1000


def run_arm(c, device, wait, size, n):
    """Yields (metric, value) for one criterion on a server that hasn't answered a wait yet."""
    w, h = size
    still = lambda: time.sleep(1.5)  # past the movement and any fling, whatever the wait said
    still()
    yield 'idle, first call, ms', round(timed(wait), 1)
    yield 'idle, ms', round(statistics.median(timed(wait) for _ in range(n)), 1)
    taps = []
    for _ in range(n):
        c.call('tap', device=device, x=w // 2, y=h // 4)
        taps.append(timed(wait))
        still()
    yield 'after a tap, ms', round(statistics.median(taps), 1)
    yield 'after a tap, answered while moving, %', round(100 * sum(t < MOVES_MS - EARLY_MS for t in taps) / n)
    scrolls = []
    for i in range(n):
        low, high = h * 9 // 10, h * 6 // 10
        y1, y2 = (low, high) if i % 2 == 0 else (high, low)
        c.call('swipe', device=device, x1=w // 2, y1=y1, x2=w // 2, y2=y2, duration_ms=100)
        scrolls.append(timed(wait))
        still()
    yield 'after a scroll, ms', round(statistics.median(scrolls), 1)


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--device', required=True, help='the booted AVD, as simee names it')
    p.add_argument('--serial', required=True, help='its adb serial, emulator-PORT')
    p.add_argument('--backend', choices=['stock', 'native'], default='stock', help='the path both criteria read by')
    p.add_argument('--calls', type=int, default=0, help='calls per state, criterion and round (10; 2 with --quick)')
    p.add_argument('--rounds', type=int, default=3)
    p.add_argument('--simee', help='simee binary (default: a release build of this checkout)')
    p.add_argument('--quick', action='store_true', help='one round, two calls: a smoke test, not a number to publish')
    p.add_argument('--no-quiet-gate', action='store_true', help='run without the quiet-host gate (a smoke run; its numbers are not published)')
    p.add_argument('--out', default=os.path.join(REPO, 'bench', 'results'))
    a = p.parse_args()
    if not shutil.which('adb'):
        print('android-idle-criteria.py: skipped: no adb on PATH', file=sys.stderr)
        return 3
    rounds = 1 if a.quick else a.rounds
    n = a.calls or (2 if a.quick else 10)
    summarize.quiet_gate(a.no_quiet_gate, targets=(a.device, a.serial))
    host_start = summarize.host()
    simee = a.simee
    if not simee:
        log('building target/release/simee')
        subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'simee'], cwd=REPO, check=True)
        simee = os.path.join(REPO, 'target', 'release', 'simee')
    workdir = tempfile.mkdtemp(prefix='si.', dir='/tmp')
    life.cleanups.append(lambda: shutil.rmtree(workdir, ignore_errors=True))
    apk = build_app(workdir)
    life.cleanups.append(lambda: subprocess.run(['adb', '-s', a.serial, 'shell', 'pm', 'uninstall', PACKAGE], capture_output=True))
    life.adb(a.serial, 'install', '-r', apk)
    sdk = life.adb(a.serial, 'shell', 'getprop', 'ro.build.version.sdk').strip()
    size = screen(a.serial)
    samples = []
    for r in range(1, rounds + 1):
        for criterion in CRITERIA if r % 2 else reversed(CRITERIA):
            # The same start for both: a new process, its frame counts at zero.
            life.adb(a.serial, 'shell', 'am', 'start', '-W', '-S', '-n', f'{PACKAGE}/.Main')
            path = os.path.join(workdir, 'simee.sock')
            if os.path.exists(path):
                os.unlink(path)
            srv = life.serve(simee, path, os.path.join(workdir, 'state'))
            c = life.Client(path)
            wait = lambda: c.call('wait_idle', device=a.device, bundle_id=PACKAGE, criterion=criterion, backend=a.backend)
            try:
                for metric, value in run_arm(c, a.device, wait, size, n):
                    log(f'round {r} {criterion} {metric}={value}')
                    samples.append({'round': r, 'arm': criterion, 'metric': metric, 'value': value, 'load1': round(os.getloadavg()[0], 2)})
            except RuntimeError as e:
                log(f'round {r} {criterion}: {e}')
                samples.append({'round': r, 'arm': criterion, 'metric': 'error', 'value': 'failed', 'load1': None})
            c.close()
            life.stop(srv)
    out = os.path.join(a.out, f'android-idle-criteria-{time.strftime("%Y%m%d-%H%M%S")}.json')
    print(summarize.finish('android-idle-criteria', samples, host_start, summarize.host(), out, ' '.join(sys.argv[1:]), CRITERIA,
                           f'API {sdk}, backend {a.backend}; median of {n} calls per state and round over one open connection to `simee serve`; '
                           f'a tap starts {MOVES_MS} ms of movement.'))
    return 0


if __name__ == '__main__':
    sys.exit(main())
