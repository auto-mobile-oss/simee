#!/usr/bin/env python3
"""Android app lifecycle through simee against adb and am: install, launch, terminate, open_url, uninstall.

    python3 -I scripts/bench/android-lifecycle.py --device AVD --serial emulator-PORT
        [--calls N] [--rounds N] [--simee BIN] [--quick] [--no-quiet-gate] [--out DIR]

Runs against a booted Android device you name (it creates, boots and deletes nothing). The test app
is built in a temporary directory from scripts/bench/android-lifecycle-app/ with the SDK's own
tools (build.sh; no downloads) and uninstalled at the end. Each round starts this checkout's release
`simee serve` on a private socket and state directory, then runs --calls (default 3, after one
uncounted cycle) cycles of these steps, once through simee's API and once through adb, the arms'
order alternating by round:

  install    simee `install`            adb install -r app.apk
  launch     simee `launch` (the app is not running; it resolves the launcher activity and waits
             for the pid)               am start -W -S -n pkg/.Main
  front      simee `launch {restart: false}` on the running app
                                        am start -W -n pkg/.Main
  open_url   simee `open_url`           am start -a android.intent.action.VIEW -d simeebench://x
  terminate  simee `terminate`          am force-stop pkg
  uninstall  simee `uninstall`          pm uninstall pkg

Every step is a round trip timed from request to answer: simee's over a connection kept open to the
server, adb's a new `adb shell` or `adb install` process, as a script would run them. Each metric
is a median over the cycles of a round; the table gives its median over rounds. The extra a simee
call spends over adb is the work it does for the caller (the launcher lookup, the pid wait).
docs/benchmarks.md ("Not yet measured" until a quiet run) names this command.
"""
import argparse, atexit, importlib.util, json, os, shutil, signal, socket, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.dont_write_bytecode = True  # no __pycache__ beside the scripts
_spec = importlib.util.spec_from_file_location('summarize', os.path.join(HERE, 'summarize.py'))
summarize = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(summarize)

PACKAGE = 'dev.simee.lifecycle'
COMPONENT = f'{PACKAGE}/.Main'
URL = 'simeebench://x/y'
STEPS = ['install', 'launch', 'front', 'open_url', 'terminate', 'uninstall']
cleanups, procs = [], []


def log(msg):
    print(f'[{time.strftime("%H:%M:%S")}] {msg}', file=sys.stderr, flush=True)


def cleanup():
    for p in procs:
        if p.poll() is None:
            p.send_signal(signal.SIGINT)
            try:
                p.wait(30)
            except subprocess.TimeoutExpired:
                p.terminate()
                p.wait(10)
    while cleanups:
        try:
            cleanups.pop()()
        except Exception as e:  # cleanup must keep going
            log(f'cleanup: {e}')


atexit.register(cleanup)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))


class Client:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.connect(path)
        self.r = self.s.makefile('rb', buffering=1 << 20)
        self.id = 0

    def call(self, method, **params):
        self.id += 1
        self.s.sendall((json.dumps({'id': self.id, 'method': method, 'params': params}) + '\n').encode())
        r = json.loads(self.r.readline())
        if not r.get('ok'):
            raise RuntimeError(f'{method}: {r.get("error", r)}')
        return r['result']

    def close(self):
        self.s.close()


def serve(simee, path, state):
    env = {k: v for k, v in os.environ.items() if not k.startswith('SIMEE_')}
    env['SIMEE_SOCKET'] = path
    env['SIMEE_STATE_DIR'] = state
    env['SIMEE_PERF_DIR'] = os.path.join(state, 'perf')
    p = subprocess.Popen([simee, 'serve'], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    procs.append(p)
    for _ in range(100):
        if os.path.exists(path):
            return p
        time.sleep(0.1)
    raise SystemExit(f'simee serve did not open {path}')


def stop(p):
    p.send_signal(signal.SIGINT)
    try:
        p.wait(30)
    except subprocess.TimeoutExpired:
        p.terminate()
        p.wait(10)
    procs.remove(p)


def adb(serial, *args, timeout=120):
    """One adb run: raises when it fails (`am start` and `pm` print errors with a zero status, so the caller checks the text too)."""
    r = subprocess.run(['adb', '-s', serial, *args], capture_output=True, text=True, timeout=timeout)
    out = r.stdout + r.stderr
    if r.returncode != 0 or 'Error' in out or 'Failure' in out or 'Exception' in out:
        raise RuntimeError(f'adb {" ".join(args)}: {out.strip()}')
    return out


def simee_steps(c, device, apk):
    return {
        'install': lambda: c.call('install', device=device, path=apk),
        'launch': lambda: c.call('launch', device=device, bundle_id=PACKAGE),
        'front': lambda: c.call('launch', device=device, bundle_id=PACKAGE, restart=False),
        'open_url': lambda: c.call('open_url', device=device, url=URL),
        'terminate': lambda: c.call('terminate', device=device, bundle_id=PACKAGE),
        'uninstall': lambda: c.call('uninstall', device=device, bundle_id=PACKAGE),
    }


def adb_steps(serial, apk):
    return {
        'install': lambda: adb(serial, 'install', '-r', apk),
        'launch': lambda: adb(serial, 'shell', 'am', 'start', '-W', '-S', '-n', COMPONENT),
        'front': lambda: adb(serial, 'shell', 'am', 'start', '-W', '-n', COMPONENT),
        'open_url': lambda: adb(serial, 'shell', 'am', 'start', '-a', 'android.intent.action.VIEW', '-d', URL),
        'terminate': lambda: adb(serial, 'shell', 'am', 'force-stop', PACKAGE),
        'uninstall': lambda: adb(serial, 'shell', 'pm', 'uninstall', PACKAGE),
    }


def cycle(steps):
    """One pass over every step, in order: step -> ms."""
    times = {}
    for name in STEPS:
        t = time.perf_counter()
        steps[name]()
        times[name] = (time.perf_counter() - t) * 1000
    return times


def run_arm(steps, n):
    """Yields (step, median ms) for n counted cycles after one uncounted."""
    cycle(steps)  # warms the server's per-device worker and adb's connection
    runs = [cycle(steps) for _ in range(n)]
    for name in STEPS:
        yield f'{name}, ms', round(statistics.median(r[name] for r in runs), 1)


def build_app(workdir):
    out = os.path.join(workdir, 'app')
    os.makedirs(out)
    r = subprocess.run(['bash', os.path.join(HERE, 'android-lifecycle-app', 'build.sh'), out], capture_output=True, text=True)
    if r.returncode != 0:
        raise SystemExit(f'building the test app: {r.stderr.strip()}')
    return r.stdout.strip().splitlines()[-1]


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--device', required=True, help='the booted AVD, as simee names it')
    p.add_argument('--serial', required=True, help='its adb serial, emulator-PORT')
    p.add_argument('--calls', type=int, default=0, help='counted cycles per arm and round (3; 1 with --quick)')
    p.add_argument('--rounds', type=int, default=3)
    p.add_argument('--simee', help='simee binary (default: a release build of this checkout)')
    p.add_argument('--quick', action='store_true', help='one round, one cycle: a smoke test, not a number to publish')
    p.add_argument('--no-quiet-gate', action='store_true', help='run without the quiet-host gate (a smoke run; its numbers are not published)')
    p.add_argument('--out', default=os.path.join(REPO, 'bench', 'results'))
    a = p.parse_args()
    if not shutil.which('adb'):
        print('android-lifecycle.py: skipped: no adb on PATH', file=sys.stderr)
        return 3
    rounds = 1 if a.quick else a.rounds
    n = a.calls or (1 if a.quick else 3)
    summarize.quiet_gate(a.no_quiet_gate, targets=(a.device, a.serial))
    host_start = summarize.host()
    simee = a.simee
    if not simee:
        log('building target/release/simee')
        subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'simee'], cwd=REPO, check=True)
        simee = os.path.join(REPO, 'target', 'release', 'simee')
    workdir = tempfile.mkdtemp(prefix='sl.', dir='/tmp')
    cleanups.append(lambda: shutil.rmtree(workdir, ignore_errors=True))
    apk = build_app(workdir)
    cleanups.append(lambda: subprocess.run(['adb', '-s', a.serial, 'shell', 'pm', 'uninstall', PACKAGE], capture_output=True))
    sdk = adb(a.serial, 'shell', 'getprop', 'ro.build.version.sdk').strip()
    build = adb(a.serial, 'shell', 'getprop', 'ro.build.type').strip()
    samples = []
    for r in range(1, rounds + 1):
        path = os.path.join(workdir, 'simee.sock')
        if os.path.exists(path):
            os.unlink(path)
        srv = serve(simee, path, os.path.join(workdir, 'state'))
        c = Client(path)
        arms = [('simee', simee_steps(c, a.device, apk)), ('adb', adb_steps(a.serial, apk))]
        if r % 2 == 0:
            arms.reverse()
        for arm, steps in arms:
            try:
                for metric, value in run_arm(steps, n):
                    log(f'round {r} {arm} {metric}={value}')
                    samples.append({'round': r, 'arm': arm, 'metric': metric, 'value': value, 'load1': round(os.getloadavg()[0], 2)})
            except (RuntimeError, subprocess.TimeoutExpired) as e:
                log(f'round {r} {arm}: {e}')
                samples.append({'round': r, 'arm': arm, 'metric': 'error', 'value': 'failed', 'load1': None})
                subprocess.run(['adb', '-s', a.serial, 'shell', 'pm', 'uninstall', PACKAGE], capture_output=True)
        c.close()
        stop(srv)
    out = os.path.join(a.out, f'android-lifecycle-{time.strftime("%Y%m%d-%H%M%S")}.json')
    print(summarize.finish('android-lifecycle', samples, host_start, summarize.host(), out, ' '.join(sys.argv[1:]), ['simee', 'adb'],
                           f'API {sdk} {build}; median of {n} cycles per step and round; simee over one open connection to `simee serve`, adb one process per step.'))
    return 0


if __name__ == '__main__':
    sys.exit(main())
