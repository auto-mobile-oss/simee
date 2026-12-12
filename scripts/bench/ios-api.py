#!/usr/bin/env python3
"""iOS API method latency through `simee serve`: round trips over one persistent connection.

    python3 -I scripts/bench/ios-api.py --suite NAME [--calls N] [--baseline SIMEE] [--simee BIN]
        [--device-type TYPE] [--runtime ID] [--device UDID] [--bundle ID] [--rounds N] [--quick] [--no-quiet-gate] [--out DIR]
    python3 -I scripts/bench/ios-api.py --list
    python3 -I scripts/bench/ios-api.py --self-test     (the script's own parsing; no device)

Creates a simulator (`simctl create`, booted with `simctl bootstatus -b`, 30 s to quieten), and
each round, for each build in turn (this checkout's release simee, and --baseline's for a
before/after, alternating), starts that build's `simee serve` on a private socket, runs the
suite over one connection and stops the server. Each method's number is the median of --calls
round trips (default 10, after one warm-up), and the table gives the median over rounds. The
device is shut down and deleted at the end; nothing else is touched.

Suites (what docs/benchmarks.md and the docs it links publish):
  lookup         location, screen                      "Per-call device lookup on a crowded host"
  introspection  processes, connections, network_state, crash_reports, and kill of a
                 just-launched Settings                "Introspection"
  launch         launch of Settings in each state of the published table   "launch, with and
                 without restart"
  input          tap, button home, key, type 10 / 20 characters, swipe 300 ms   "iOS input
                 defaults" (the timings; recognition needs the test app, which isn't in the repo)
  prefs          prefs_stores, prefs_read of every store and of one, prefs_read fresh, for
                 --bundle                               docs/ios.md's preferences table
  prefs-app      against the test app scripts/bench/ios-prefs-app (built and installed here, its
                 --bundle ignored): prefs_write of each type and how long until the running app's
                 UserDefaults has it, and an in-app write (the app's own, once a second) to the
                 prefs_watch event                     "iOS: app preferences" writes and feed
  mem            mem_vmmap, mem_heap, mem_leaks of a running Settings (median of --calls 3)
                 docs/api.md's mem_* costs
  defaults       locale language read, accessibility read, keyboard_layout read, defaults_read of
                 the global domain, defaults_write of a scratch domain: the methods that ran the
                 device's `defaults` per call (#2744)   "iOS preferences through the helper"
  pointer        an iPad's `pointer` click: the first click of a fresh server (it homes) and the
                 later ones, at targets spread over the screen with Settings in front (an iPad
                 device type is used)    "iPad pointer click" (timings only; placement needs the
                 test app)
  gestures       tap and a 300 ms swipe beside pinch (300 ms), multi_touch tap with 2 and 5 fingers
                 and a 2-finger swipe, a 3-point drag_path (200 ms a segment) and drag_and_drop
                 (its defaults: 600 ms press, 500 ms drag, 200 ms pause), with Settings in front
                 (#1176; timings only: the effect is checked on a device by hand)

--device UDID uses that booted simulator instead of creating one (a lane that claimed and booted it);
it is neither shut down nor deleted.

Defaults: --device-type "iPhone 17 Pro" ("iPad Pro 13-inch (M5)" for pointer), --runtime the
newest iOS runtime, --bundle com.apple.Preferences. --quick: one round, 3 calls.
"""
import argparse, atexit, datetime, importlib.util, json, os, shutil, signal, socket, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.dont_write_bytecode = True  # no __pycache__ beside the scripts
_spec = importlib.util.spec_from_file_location('summarize', os.path.join(HERE, 'summarize.py'))
summarize = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(summarize)

SETTINGS = 'com.apple.Preferences'
SUITES = ['lookup', 'introspection', 'launch', 'input', 'prefs', 'prefs-app', 'defaults', 'mem', 'pointer', 'gestures']
PROBE = 'dev.simee.prefsprobe'
# prefs_write of each type the iOS backend holds, as (type, value); a round writes each with a new value.
PROBE_WRITES = [
    ('string', lambda i: f'v{i}'),
    ('int', lambda i: i),
    ('long', lambda i: 9007199254740993 + i),
    ('float', lambda i: i + 0.5),
    ('double', lambda i: i + 0.25),
    ('bool', lambda i: i % 2 == 0),
    ('date', lambda i: f'2026-11-27T10:00:{i % 60:02d}.25Z'),
    ('data', lambda i: ['AAEC', 'AQID', 'AgME'][i % 3]),
    ('array', lambda i: [{'type': 'long', 'value': i}, {'type': 'string', 'value': 'b'}]),
    ('dictionary', lambda i: {'k': {'type': 'long', 'value': i}}),
]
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


def xcode_env():
    """The Xcode simee picks (scripts/xcode-env.sh: a dangling xcode-select falls back to an installed
    Xcode), for this process and the simee and simctl children it starts."""
    if sys.platform != 'darwin' or os.environ.get('DEVELOPER_DIR'):
        return
    env_sh = os.path.join(REPO, 'scripts', 'xcode-env.sh')
    out = subprocess.run(['bash', '-c', '. "$1" >&2; printf %s "${DEVELOPER_DIR:-}"', 'bash', env_sh],
                         stdout=subprocess.PIPE, text=True).stdout
    if out:
        os.environ['DEVELOPER_DIR'] = out


def simctl(*args, check=True):
    return subprocess.run(['xcrun', 'simctl', *args], capture_output=True, text=True, check=check).stdout.strip()


def newest_runtime():
    rs = [r for r in json.loads(simctl('list', 'runtimes', '-j'))['runtimes']
          if r.get('isAvailable') and '.iOS-' in r['identifier']]
    rs.sort(key=lambda r: [int(x) for x in r['version'].split('.')])
    return rs[-1]['identifier'] if rs else None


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


def timed(fn):
    t = time.perf_counter()
    fn()
    return (time.perf_counter() - t) * 1000


def med(fn, n, warm=True):
    if warm:
        fn()
    return statistics.median([timed(fn) for _ in range(n)])


def serve(simee, path):
    env = {k: v for k, v in os.environ.items() if not k.startswith('SIMEE_')}
    env['SIMEE_SOCKET'] = path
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


def run_suite(c, suite, dev, n, bundle):
    """Yields (metric, ms) for one round."""
    if suite == 'lookup':
        yield 'location, ms', med(lambda: c.call('location', device=dev, latitude=37.3349, longitude=-122.009), n)
        yield 'screen, ms', med(lambda: c.call('screen', device=dev), n)
    elif suite == 'introspection':
        for m in ('processes', 'connections', 'network_state', 'crash_reports'):
            yield f'{m}, ms', med(lambda m=m: c.call(m, device=dev), n)
        ts = []
        for _ in range(n):
            pid = c.call('launch', device=dev, bundle_id=SETTINGS)['pid']
            time.sleep(1.0)
            ts.append(timed(lambda: c.call('kill', device=dev, pid=pid)))
            time.sleep(0.5)
        yield 'kill of a just-launched app, ms', statistics.median(ts)
    elif suite == 'launch':
        def case(prep):
            ts = []
            for _ in range(n):
                restart = prep()
                ts.append(timed(lambda: c.call('launch', device=dev, bundle_id=SETTINGS, restart=restart)))
            return statistics.median(ts)

        def not_running():
            c.call('terminate', device=dev, bundle_id=SETTINGS); time.sleep(1); return True

        def after_terminate():
            c.call('terminate', device=dev, bundle_id=SETTINGS); return True

        def running(restart, background=False):
            def prep():
                c.call('launch', device=dev, bundle_id=SETTINGS); time.sleep(4)
                if background:
                    c.call('button', device=dev, button='home'); time.sleep(1)
                return restart
            return prep

        def after_cold_launch():
            c.call('terminate', device=dev, bundle_id=SETTINGS); time.sleep(1)
            c.call('launch', device=dev, bundle_id=SETTINGS); time.sleep(1); return False

        yield 'not running (1 s after terminate), ms', case(not_running)
        yield 'right after terminate, ms', case(after_terminate)
        yield 'running, restart true, ms', case(running(True))
        yield 'running in the background, restart false, ms', case(running(False, background=True))
        yield 'running in front and settled, restart false, ms', case(running(False))
        yield '1 s after a cold launch, restart false, ms', case(after_cold_launch)
    elif suite == 'input':
        c.call('launch', device=dev, bundle_id=SETTINGS); time.sleep(3)
        yield 'tap (default hold), ms', med(lambda: c.call('tap', device=dev, x=600, y=2500), n)
        yield 'button home (default hold), ms', med(lambda: c.call('button', device=dev, button='home'), n)
        yield 'key, ms', med(lambda: c.call('key', device=dev, usage=4), n)
        yield 'type, 10 characters, ms', med(lambda: c.call('type', device=dev, text='abcdefghij'), n)
        yield 'type, 20 characters, ms', med(lambda: c.call('type', device=dev, text='abcdefghijklmnopqrst'), n)
        yield 'swipe, duration_ms 300, ms', med(lambda: c.call('swipe', device=dev, x1=600, y1=1800, x2=600, y2=1300, duration_ms=300), n)
    elif suite == 'prefs':
        c.call('launch', device=dev, bundle_id=bundle); time.sleep(2)
        stores = c.call('prefs_stores', device=dev, bundle_id=bundle)
        ids = [s.get('id') for s in (stores if isinstance(stores, list) else stores.get('stores', []))]
        yield 'prefs_stores, warm, ms', med(lambda: c.call('prefs_stores', device=dev, bundle_id=bundle), n)
        yield 'prefs_read of every store, ms', med(lambda: c.call('prefs_read', device=dev, bundle_id=bundle), n)
        if ids and ids[0]:
            yield 'prefs_read of one store, ms', med(lambda: c.call('prefs_read', device=dev, bundle_id=bundle, store=ids[0]), n)
        yield 'prefs_read fresh, ms', med(lambda: c.call('prefs_read', device=dev, bundle_id=bundle, fresh=True), min(n, 5))
    elif suite == 'prefs-app':
        yield from prefs_app(c, dev, n)
    elif suite == 'defaults':
        yield 'locale (language read), ms', med(lambda: c.call('locale', device=dev, setting='language'), n)
        yield 'accessibility (read), ms', med(lambda: c.call('accessibility', device=dev), n)
        yield 'keyboard_layout (read), ms', med(lambda: c.call('keyboard_layout', device=dev), n)
        yield 'defaults_read of the global domain, ms', med(lambda: c.call('defaults_read', device=dev, domain='NSGlobalDomain'), n)
        yield 'defaults_write, ms', med(lambda: c.call('defaults_write', device=dev, domain='dev.simee.bench', key='k', value='v'), n)
    elif suite == 'mem':
        c.call('launch', device=dev, bundle_id=SETTINGS); time.sleep(3)
        for m in ('mem_vmmap', 'mem_heap', 'mem_leaks'):
            yield f'{m}, ms', med(lambda m=m: c.call(m, device=dev, bundle_id=SETTINGS), max(1, min(n, 3)), warm=False)
    elif suite == 'pointer':
        size = c.call('screen', device=dev)
        w, h = size.get('width', 2064), size.get('height', 2752)
        targets = [(int(w * (0.15 + 0.7 * ((i * 7) % 20) / 19)), int(h * (0.15 + 0.7 * ((i * 11) % 20) / 19))) for i in range(20)]
        c.call('launch', device=dev, bundle_id=SETTINGS); time.sleep(3)
        x, y = targets[0]
        yield 'first click (homes), ms', timed(lambda: c.call('pointer', device=dev, x=x, y=y, action='click'))
        later = [timed(lambda t=t: c.call('pointer', device=dev, x=t[0], y=t[1], action='click')) for t in targets[1:1 + max(3, n // 3)]]
        yield 'later click, ms', statistics.median(later)
    elif suite == 'gestures':
        yield from gestures(c, dev, n)


def gestures(c, dev, n):
    """Per-call times of the multi-touch methods next to tap and swipe (one round). Points are
    fractions of the screen, so any iPhone or iPad works; Settings is relaunched between methods
    so a drag or pinch that changed its screen doesn't carry over."""
    size = c.call('screen', device=dev)
    w, h = size.get('width', 1206), size.get('height', 2622)

    def at(fx, fy):
        return {'x': int(w * fx), 'y': int(h * fy)}

    calls = [
        ('tap (default hold)', lambda: c.call('tap', device=dev, **at(0.5, 0.95))),
        ('swipe, duration_ms 300', lambda: c.call('swipe', device=dev, x1=int(w * 0.5), y1=int(h * 0.7),
                                                  x2=int(w * 0.5), y2=int(h * 0.5), duration_ms=300)),
        ('pinch, duration_ms 300', lambda: c.call('pinch', device=dev, direction='out', **at(0.5, 0.5))),
        ('multi_touch tap, 2 fingers', lambda: c.call('multi_touch', device=dev, action='tap', fingers=2, **at(0.5, 0.95))),
        ('multi_touch tap, 5 fingers', lambda: c.call('multi_touch', device=dev, action='tap', fingers=5, **at(0.5, 0.95))),
        ('multi_touch swipe, 2 fingers', lambda: c.call('multi_touch', device=dev, action='swipe', fingers=2,
                                                        direction='up', **at(0.5, 0.6))),
        ('drag_path, 3 points', lambda: c.call('drag_path', device=dev, points=[at(0.3, 0.6), at(0.5, 0.5), at(0.7, 0.6)])),
        ('drag_and_drop (defaults)', lambda: c.call('drag_and_drop', device=dev, **{'from': at(0.5, 0.6), 'to': at(0.5, 0.4)})),
    ]
    for name, call in calls:
        c.call('launch', device=dev, bundle_id=SETTINGS)
        time.sleep(1)
        yield f'{name}, ms', med(call, n)


probe_logs = {}


def probe_log(dev):
    """The test app's log lines as (wall time, kind, rest)."""
    path = probe_logs.get(dev)
    if path is None:  # asked once: the container stays put while the app stays installed
        path = probe_logs[dev] = os.path.join(simctl('get_app_container', dev, PROBE, 'data'), 'Documents', 'seen.log')
    try:
        with open(path) as f:
            parts = [(line.rstrip('\n').split(' ', 2) + [''])[:3] for line in f if line.strip()]
    except FileNotFoundError:
        return []
    return [(float(t), kind, rest) for t, kind, rest in parts]


def probe_seen(dev, key, after, timeout=5.0):
    """When the app first logged `key` changing at or after `after` (wall seconds)."""
    end = time.time() + timeout
    while time.time() < end:
        for t, kind, rest in probe_log(dev):
            if kind == 'SEEN' and t >= after and rest.startswith(key + ' '):
                return t
        time.sleep(0.01)
    raise RuntimeError(f'the test app never saw {key} change')


def parse_at(at):
    """A feed event's `at` (RFC 3339 UTC, 0 to 9 fraction digits) as epoch seconds. Python 3.9's
    fromisoformat takes only 3 or 6 digits, so the fraction is read by hand."""
    base, _, frac = at.rstrip('Z').partition('.')
    t = datetime.datetime.strptime(base, '%Y-%m-%dT%H:%M:%S').replace(tzinfo=datetime.timezone.utc).timestamp()
    return t + (int(frac) / 10 ** len(frac) if frac else 0.0)


def self_test():
    for at, want in [('2026-12-04T13:38:41Z', 0.0), ('2026-12-04T13:38:41.5Z', 0.5),
                     ('2026-12-04T13:38:41.1234567Z', 0.1234567), ('2026-12-04T13:38:41.123456789Z', 0.123456789)]:
        got = parse_at(at) - 1796391521
        assert abs(got - want) < 1e-6, (at, got)
    print('ios-api.py: self-test ok')


probe_round = [0]


def prefs_app(c, dev, n):
    """Writes the running test app sees, and its own writes through the feed (one round)."""
    probe_round[0] += 1
    i = probe_round[0]
    c.call('launch', device=dev, bundle_id=PROBE, restart=True)
    time.sleep(2)
    calls, seen = [], []
    for k, (typ, value) in enumerate(PROBE_WRITES):
        key = f'bench_{k}'
        t0 = time.time()
        calls.append(timed(lambda: c.call('prefs_write', device=dev, bundle_id=PROBE, store=PROBE, key=key, type=typ, value=value(i))))
        seen.append((probe_seen(dev, key, t0) - t0) * 1000)
    yield 'prefs_write (each of 10 types), ms', statistics.median(calls)
    yield 'prefs_write call to the running app having the value, ms', statistics.median(seen)
    t0 = time.time()
    c.call('prefs_delete', device=dev, bundle_id=PROBE, store=PROBE, key='bench_0')
    yield 'prefs_delete call to the running app missing the key, ms', (probe_seen(dev, 'bench_0', t0) - t0) * 1000
    # The feed: start it, let its in-device observer come up, then match n of the app's writes.
    cursor = c.call('prefs_watch', device=dev, bundle_id=PROBE, store=PROBE)['cursor']
    time.sleep(3)
    cursor = c.call('prefs_watch', device=dev, bundle_id=PROBE, store=PROBE, cursor=cursor, wait_ms=0)['cursor']
    events = []
    end = time.time() + n + 2
    while time.time() < end:
        r = c.call('prefs_watch', device=dev, bundle_id=PROBE, store=PROBE, cursor=cursor, wait_ms=2000)
        cursor = r['cursor']
        events += r['events']
    c.call('prefs_watch', device=dev, bundle_id=PROBE, store=PROBE, cursor=cursor, stop=True)
    wrote = {int(rest.split()[1]): t for t, kind, rest in probe_log(dev) if kind == 'WROTE'}
    lags = []
    for e in events:
        if e['key'] == 'inapp_tick' and e.get('new') and e['new']['value'] in wrote:
            lags.append((parse_at(e['at']) - wrote[e['new']['value']]) * 1000)
    if not lags:
        raise RuntimeError('the feed reported none of the app\'s writes')
    yield 'in-app write to the prefs_watch event, ms', statistics.median(lags)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter, usage=argparse.SUPPRESS)
    p.add_argument('--suite', choices=SUITES)
    p.add_argument('--list', action='store_true')
    p.add_argument('--self-test', action='store_true', help='check the script\'s own parsing, no device')
    p.add_argument('--calls', type=int)
    p.add_argument('--baseline')
    p.add_argument('--simee')
    p.add_argument('--device-type')
    p.add_argument('--runtime')
    p.add_argument('--device', help='a booted simulator to use instead of creating one (kept)')
    p.add_argument('--bundle', default=SETTINGS)
    p.add_argument('--rounds', type=int, default=3)
    p.add_argument('--quick', action='store_true')
    p.add_argument('--no-quiet-gate', action='store_true', help='skip the quiet-host gate (a smoke run; its numbers are not published)')
    p.add_argument('--out', default=os.path.join(REPO, 'bench', 'results'))
    a = p.parse_args()
    if a.self_test:
        self_test()
        return 0
    if a.list:
        print('\n'.join(SUITES))
        return 0
    if not a.suite:
        p.error('--suite is required (--list names them)')
    xcode_env()
    if sys.platform != 'darwin' or subprocess.run(['xcrun', 'simctl', 'help'], capture_output=True).returncode:
        print('ios-api.py: skipped: iOS needs macOS with Xcode', file=sys.stderr)
        return 3
    rounds = 1 if a.quick else a.rounds
    n = a.calls or (3 if a.quick else 10)
    runtime = a.runtime or newest_runtime()
    if not runtime:
        print('ios-api.py: skipped: no iOS simulator runtime installed', file=sys.stderr)
        return 3
    dtype = a.device_type or ('iPad Pro 13-inch (M5)' if a.suite == 'pointer' else 'iPhone 17 Pro')
    summarize.quiet_gate(a.no_quiet_gate)
    host_start = summarize.host()
    simee = a.simee
    if not simee:
        log('building target/release/simee')
        subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'simee'], cwd=REPO, check=True)
        simee = os.path.join(REPO, 'target', 'release', 'simee')
    builds = [simee] + ([a.baseline] if a.baseline else [])
    label = (lambda b: 'simee') if not a.baseline else (lambda b: 'after' if b == simee else 'before')
    if a.device:
        udid = a.device
        found = [(d.get('deviceTypeIdentifier', d['name']).rsplit('.', 1)[-1], rt)
                 for rt, devs in json.loads(simctl('list', 'devices', '-j'))['devices'].items()
                 for d in devs if d['udid'] == udid]
        if not found:
            sys.exit(f'ios-api: no simulator {udid} (simctl list devices)')
        dtype, runtime = found[0]
        log(f'using {dtype} {runtime} {udid}')
    else:
        udid = simctl('create', f'simee-bench-api-{a.suite}-{os.getpid()}', dtype, runtime)
        cleanups.append(lambda: (simctl('shutdown', udid, check=False), simctl('delete', udid, check=False), log(f'deleted {udid}')))
        log(f'created {dtype} {runtime} {udid}')
        simctl('bootstatus', udid, '-b')
        time.sleep(10 if a.quick else 30)
    sockdir = tempfile.mkdtemp(prefix='sb.', dir='/tmp')
    cleanups.append(lambda: shutil.rmtree(sockdir, ignore_errors=True))
    if a.suite == 'prefs-app':
        build = os.path.join(HERE, 'ios-prefs-app', 'build.sh')
        built = subprocess.run(['bash', build, sockdir], capture_output=True, text=True)
        if built.returncode:
            sys.stderr.write(built.stdout + built.stderr)
            raise SystemExit(f'ios-api.py: building the test app failed (exit {built.returncode})')
        app = built.stdout.strip()
        simctl('install', udid, app)
        log(f'installed {PROBE}')
    samples = []
    for r in range(1, rounds + 1):
        order = builds if r % 2 or len(builds) == 1 else builds[::-1]
        for b in order:
            path = os.path.join(sockdir, f'{label(b)}.sock')
            if os.path.exists(path):
                os.unlink(path)
            srv = serve(b, path)
            c = Client(path)
            try:
                for metric, ms in run_suite(c, a.suite, udid, n, a.bundle):
                    log(f'round {r} {label(b)} {metric}={ms:.2f}')
                    samples.append({'round': r, 'arm': label(b), 'metric': metric, 'value': round(ms, 2), 'load1': round(os.getloadavg()[0], 2)})
            except RuntimeError as e:
                log(f'round {r} {label(b)}: {e}')
                samples.append({'round': r, 'arm': label(b), 'metric': 'error', 'value': 'failed', 'load1': None})
            c.close()
            stop(srv)
    if not samples:
        return 1
    out = os.path.join(a.out, f'ios-api-{a.suite}-{time.strftime("%Y%m%d-%H%M%S")}.json')
    print(summarize.finish(f'ios-api {a.suite}', samples, host_start, summarize.host(), out, ' '.join(sys.argv[1:]),
                           ['before', 'after', 'simee'], f'{dtype}, {runtime}; median of {n} round trips per method and round, one connection.'))
    return 0


if __name__ == '__main__':
    sys.exit(main())
