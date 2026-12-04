#!/usr/bin/env python3
"""Android app preferences through `simee serve`: a write until the app has it, and the change feed's lag.

    python3 -I scripts/bench/android-prefs.py --device AVD --serial emulator-PORT [--writes N] [--rounds N]
        [--simee BIN] [--quick] [--no-quiet-gate] [--out DIR]
    python3 -I scripts/bench/android-prefs.py --self-test     (the clock mapping and parsing; no device)

Runs against a booted Android device you name (it creates, boots and deletes nothing) and the test
app scripts/bench/android-prefs-app (built here with the SDK's tools, installed, and left installed:
`dev.simee.prefsbench`, debuggable). The app keeps a SharedPreferences store and a DataStore
stand-in (the real Jetpack DataStore is a Maven download; the stand-in writes the same
`files/datastore/*.preferences_pb` file the same way, temp file renamed over the store). Each round
starts this checkout's release `simee serve` on a private socket and, for each store in turn:

  write      --writes `prefs_write` calls of a long (the app is running; simee stops it, writes and
             launches it again): the call's own time, and the time from the call until the relaunched
             app logs the new value. The log is read with `logcat -d` every 50 ms, so this reads
             up to one adb round trip (about 20 to 50 ms) late.
  feed       the app writes `tick` = 1..--writes, 1.3 s apart (SharedPreferences `apply()`, or the
             DataStore stand-in's rename); the time from each write to the `prefs_watch` event
             carrying it, median and p90, and how many of the writes the feed reported.

Guest times (the app's `System.currentTimeMillis()`) are mapped onto the host clock through the
tightest of 9 `adb shell date` reads each bracketed by host reads (offset = host midpoint - guest),
so the error is half that read's round trip, which is printed. Default 3 rounds of 20 writes
(--quick: 1 round of 5). docs/benchmarks.md ("Not yet measured" until a quiet run) quotes it.
"""
import argparse, atexit, datetime, importlib.util, json, os, re, shutil, signal, socket, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.dont_write_bytecode = True  # no __pycache__ beside the scripts
_spec = importlib.util.spec_from_file_location('summarize', os.path.join(HERE, 'summarize.py'))
summarize = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(summarize)

PKG = 'dev.simee.prefsbench'
STORES = [('SharedPreferences', 'sp', 'shared_prefs/bench.xml'), ('DataStore stand-in', 'ds', 'datastore/bench.preferences_pb')]
GAP_MS = 1300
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


def adb(serial, *args, timeout=60):
    return subprocess.run(['adb', '-s', serial, *args], capture_output=True, text=True, timeout=timeout).stdout


def parse_at(at):
    """A feed event's `at` (RFC 3339 UTC, 0 to 9 fraction digits) as epoch seconds."""
    base, _, frac = at.rstrip('Z').partition('.')
    t = datetime.datetime.strptime(base, '%Y-%m-%dT%H:%M:%S').replace(tzinfo=datetime.timezone.utc).timestamp()
    return t + (int(frac) / 10 ** len(frac) if frac else 0.0)


def pick_offset(reads):
    """From (host before, guest, host after) reads in seconds: (offset, rtt) of the tightest, where
    host time = guest time + offset."""
    h0, g, h1 = min(reads, key=lambda r: r[2] - r[0])
    return (h0 + h1) / 2 - g, h1 - h0


def clock_offset(serial, n=9):
    reads = []
    for _ in range(n):
        h0 = time.time()
        out = adb(serial, 'shell', 'date', '+%s.%N').strip()
        h1 = time.time()
        reads.append((h0, float(out), h1))
    return pick_offset(reads)


def applog(serial):
    """The app's log lines as (kind, store, number, guest ms) for LOADED and WROTE."""
    rows = []
    for line in adb(serial, 'logcat', '-d', '-v', 'raw', '-s', 'PREFBENCH:I').splitlines():
        m = re.match(r'(LOADED|WROTE) (\w+) (-?\d+) (\d+)$', line.strip())
        if m:
            rows.append((m.group(1), m.group(2), int(m.group(3)), int(m.group(4))))
    return rows


def write_arm(c, device, serial, store, tag, seq0, n, offset):
    """prefs_write calls and the relaunched app having the value: (call ms list, seen ms list)."""
    calls, seen = [], []
    for k in range(n):
        seq = seq0 + k
        adb(serial, 'logcat', '-c')
        adb(serial, 'shell', 'am', 'start', '-n', f'{PKG}/.Main')
        time.sleep(0.5)
        t0 = time.time()
        c.call('prefs_write', device=device, bundle_id=PKG, store=store, key='bench_seq', type='long', value=seq)
        calls.append((time.time() - t0) * 1000)
        end = time.time() + 15
        while time.time() < end:
            hit = next((g for kind, s, v, g in applog(serial) if kind == 'LOADED' and s == tag and v == seq), None)
            if hit is not None:
                seen.append((hit / 1000 + offset - t0) * 1000)
                break
            time.sleep(0.05)
        else:
            raise RuntimeError(f'the relaunched app never loaded {tag} bench_seq={seq}')
    return calls, seen


def feed_arm(c, device, serial, store, tag, n, offset):
    """In-app writes to prefs_watch events: (lag ms list, events matched)."""
    adb(serial, 'shell', 'am', 'force-stop', PKG)
    cursor = c.call('prefs_watch', device=device, bundle_id=PKG, store=store)['cursor']
    time.sleep(3)  # the feed's shell comes up
    cursor = c.call('prefs_watch', device=device, bundle_id=PKG, store=store, cursor=cursor, wait_ms=0)['cursor']
    adb(serial, 'logcat', '-c')
    adb(serial, 'shell', 'am', 'start', '-n', f'{PKG}/.Main', '--es', 'mode', 'tick', '--es', 'store', tag,
        '--ei', 'count', str(n), '--ei', 'gap', str(GAP_MS))
    events = []
    end = time.time() + n * GAP_MS / 1000 + 5
    while time.time() < end:
        r = c.call('prefs_watch', device=device, bundle_id=PKG, store=store, cursor=cursor, wait_ms=1000)
        cursor = r['cursor']
        events += [e for e in r['events'] if e['key'] == 'tick' and e.get('new')]
    c.call('prefs_watch', device=device, bundle_id=PKG, store=store, cursor=cursor, stop=True)
    wrote = {v: g for kind, s, v, g in applog(serial) if kind == 'WROTE' and s == tag}
    lags = []
    for e in events:
        w = wrote.get(e['new']['value'])
        if w is not None:
            lags.append((parse_at(e['at']) - (w / 1000 + offset)) * 1000)
    if not lags:
        raise RuntimeError(f'the feed reported none of the app\'s {tag} writes')
    return lags, len(lags)


def run_round(c, device, serial, r, n):
    """Yields (metric, value) for one round."""
    offset, rtt = clock_offset(serial)
    log(f'guest clock mapped, error within {rtt * 500:.1f} ms')
    yield 'clock mapping error bound, ms', round(rtt * 500, 1)
    for name, tag, store in STORES:
        calls, seen = write_arm(c, device, serial, store, tag, r * 1000, n, offset)
        yield f'{name}: prefs_write call, ms', round(statistics.median(calls), 1)
        yield f'{name}: prefs_write call to the relaunched app having the value, ms', round(statistics.median(seen), 1)
        lags, got = feed_arm(c, device, serial, store, tag, n, offset)
        yield f'{name}: in-app write to the prefs_watch event, median ms', round(statistics.median(lags), 1)
        yield f'{name}: in-app write to the prefs_watch event, p90 ms', round(summarize.percentile(lags, 90), 1)
        yield f'{name}: writes the feed reported, of {n}', got


def self_test():
    for at, want in [('2026-12-04T13:38:41Z', 0.0), ('2026-12-04T13:38:41.5Z', 0.5), ('2026-12-04T13:38:41.123456789Z', 0.123456789)]:
        assert abs(parse_at(at) - 1796391521 - want) < 1e-6, at
    # The tightest read wins; the offset is the host midpoint minus the guest clock.
    off, rtt = pick_offset([(100.0, 40.0, 100.05), (200.0, 140.01, 200.01), (300.0, 240.0, 300.03)])
    assert abs(rtt - 0.01) < 1e-9 and abs(off - (200.005 - 140.01)) < 1e-9, (off, rtt)
    assert summarize.percentile([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 90) == 9.1
    print('android-prefs.py: self-test ok')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter, usage=argparse.SUPPRESS)
    p.add_argument('--device', help='the AVD name simee knows the device by')
    p.add_argument('--serial', help='its adb serial (emulator-PORT)')
    p.add_argument('--self-test', action='store_true', help='check the clock mapping and parsing, no device')
    p.add_argument('--writes', type=int)
    p.add_argument('--rounds', type=int, default=3)
    p.add_argument('--simee')
    p.add_argument('--quick', action='store_true')
    p.add_argument('--no-quiet-gate', action='store_true', help='skip the quiet-host gate (a smoke run; its numbers are not published)')
    p.add_argument('--out', default=os.path.join(REPO, 'bench', 'results'))
    a = p.parse_args()
    if a.self_test:
        self_test()
        return 0
    if not a.device or not a.serial:
        p.error('--device and --serial are required')
    if not shutil.which('adb'):
        print('android-prefs.py: skipped: no adb on PATH', file=sys.stderr)
        return 3
    rounds = 1 if a.quick else a.rounds
    n = a.writes or (5 if a.quick else 20)
    summarize.quiet_gate(a.no_quiet_gate, targets=(a.device, a.serial))
    host_start = summarize.host()
    simee = a.simee
    if not simee:
        log('building target/release/simee')
        subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'simee'], cwd=REPO, check=True)
        simee = os.path.join(REPO, 'target', 'release', 'simee')
    sdk = adb(a.serial, 'shell', 'getprop', 'ro.build.version.sdk').strip()
    build = adb(a.serial, 'shell', 'getprop', 'ro.build.type').strip()
    sockdir = tempfile.mkdtemp(prefix='sp.', dir='/tmp')
    cleanups.append(lambda: shutil.rmtree(sockdir, ignore_errors=True))
    built = subprocess.run(['bash', os.path.join(HERE, 'android-prefs-app', 'build.sh'), sockdir], capture_output=True, text=True)
    if built.returncode:
        sys.stderr.write(built.stdout + built.stderr)
        raise SystemExit(f'android-prefs.py: building the test app failed (exit {built.returncode})')
    out = adb(a.serial, 'install', '-r', built.stdout.strip())
    if 'Success' not in out:
        raise SystemExit(f'android-prefs.py: installing the test app failed: {out.strip()}')
    log(f'installed {PKG}')
    samples = []
    for r in range(1, rounds + 1):
        path = os.path.join(sockdir, 'simee.sock')
        if os.path.exists(path):
            os.unlink(path)
        srv = serve(simee, path, os.path.join(sockdir, 'state'))
        c = Client(path)
        try:
            for metric, value in run_round(c, a.device, a.serial, r, n):
                log(f'round {r} {metric}={value}')
                samples.append({'round': r, 'arm': 'simee', 'metric': metric, 'value': value, 'load1': round(os.getloadavg()[0], 2)})
        except RuntimeError as e:
            log(f'round {r}: {e}')
            samples.append({'round': r, 'arm': 'simee', 'metric': 'error', 'value': 'failed', 'load1': None})
        c.close()
        stop(srv)
    if not samples:
        return 1
    result = os.path.join(a.out, f'android-prefs-{time.strftime("%Y%m%d-%H%M%S")}.json')
    print(summarize.finish('android-prefs', samples, host_start, summarize.host(), result, ' '.join(sys.argv[1:]), ['simee'],
                           f'API {sdk} {build}, {PKG}; median of {n} writes per store and round, one connection.'))
    return 0


if __name__ == '__main__':
    sys.exit(main())
