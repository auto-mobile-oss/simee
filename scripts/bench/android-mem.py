#!/usr/bin/env python3
"""Android memory tools' cost through `simee serve`: wall time, output size and the app's pause.

    python3 -I scripts/bench/android-mem.py --device AVD --serial emulator-PORT --bundle PACKAGE
        [--component PKG/.Activity] [--calls N] [--rounds N] [--simee BIN] [--quick] [--no-quiet-gate] [--out DIR]

Runs against a booted Android device you name (it creates, boots and deletes nothing) and an app
already installed on it. Each round starts this checkout's release `simee serve` on a private
socket with a private state directory (the hprof records `mem_heap` keeps go there and are removed
at the end), starts the app with `am start -W` when --component is given, and times --calls round
trips (default 3, after one warm-up) of each of `mem_vmmap`, `mem_meminfo`, `mem_leaks` and
`mem_heap`; the table gives each measure's median over rounds. Besides the wall time it records:

  output, KiB   the size of what the tool printed: `raw` for mem_vmmap (smaps and smaps_rollup),
                mem_meminfo (`dumpsys meminfo -d`) and mem_leaks (`--unreachable`), the hprof
                for mem_heap
  pause, ms     how long the app's threads were stopped, read from the device's log for the
                same call: libmemunreachable's `collecting thread info` to `collection thread done`
                for mem_leaks, ART's `hprof: heap dump completed (…) in N ms` for mem_heap
                (hprof.cc writes the dump with every thread suspended)

The device's log is cleared before each logged call (`logcat -c`): run it on a device of your own.
docs/benchmarks.md ("Not yet measured" until a quiet run) and docs/api.md's Android memory tools quote it.
"""
import argparse, atexit, importlib.util, json, os, re, shutil, signal, socket, statistics, subprocess, sys, tempfile, time
from datetime import datetime

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.dont_write_bytecode = True  # no __pycache__ beside the scripts
_spec = importlib.util.spec_from_file_location('summarize', os.path.join(HERE, 'summarize.py'))
summarize = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(summarize)

METHODS = ['mem_vmmap', 'mem_meminfo', 'mem_leaks', 'mem_heap']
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


STAMP = re.compile(r'^(\d\d-\d\d \d\d:\d\d:\d\d\.\d{3})')


def stamp(line):
    m = STAMP.match(line)
    return datetime.strptime(m.group(1), '%m-%d %H:%M:%S.%f') if m else None


def pause_ms(method, logcat):
    """The app's pause for one call, from the device's log; None when the log doesn't say."""
    lines = logcat.splitlines()
    if method == 'mem_leaks':
        start = next((stamp(l) for l in lines if 'libmemunreachable' in l and 'collecting thread info' in l), None)
        done = next((stamp(l) for l in lines if 'libmemunreachable' in l and 'collection thread done' in l), None)
        return (done - start).total_seconds() * 1000 if start and done else None
    if method == 'mem_heap':
        for l in lines:
            m = re.search(r'hprof: heap dump completed \(.*?\) in ([\d.]+)(ms|s|us)\b', l)
            if m:
                return float(m.group(1)) * {'ms': 1, 's': 1000, 'us': 0.001}[m.group(2)]
    return None


def call(c, method, device, bundle):
    params = {'device': device, 'bundle_id': bundle}
    if method != 'mem_heap':
        params['raw'] = True
    t = time.perf_counter()
    r = c.call(method, **params)
    ms = (time.perf_counter() - t) * 1000
    if method == 'mem_heap':
        size = (r.get('record') or {}).get('bytes') or (os.path.getsize(r['path']) if r.get('path') else 0)
    else:
        size = len(r.get('raw', '').encode())
    return ms, size


def run_round(c, device, serial, bundle, n):
    """Yields (metric, value) for one round."""
    for method in METHODS:
        call(c, method, device, bundle)  # warm-up
        walls, sizes, pauses = [], [], []
        for _ in range(n):
            if method in ('mem_leaks', 'mem_heap'):
                adb(serial, 'logcat', '-c')
            ms, size = call(c, method, device, bundle)
            walls.append(ms)
            sizes.append(size)
            if method in ('mem_leaks', 'mem_heap'):
                p = pause_ms(method, adb(serial, 'logcat', '-d'))
                if p is not None:
                    pauses.append(p)
        yield f'{method}, ms', round(statistics.median(walls), 1)
        yield f'{method} output, KiB', round(statistics.median(sizes) / 1024, 1)
        if pauses:
            yield f'{method} pause, ms', round(statistics.median(pauses), 1)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter, usage=argparse.SUPPRESS)
    p.add_argument('--device', required=True, help='the AVD name simee knows the device by')
    p.add_argument('--serial', required=True, help='its adb serial (emulator-PORT)')
    p.add_argument('--bundle', required=True, help='an installed app, debuggable for mem_leaks')
    p.add_argument('--component', help='started with am start -W before each round')
    p.add_argument('--calls', type=int)
    p.add_argument('--rounds', type=int, default=3)
    p.add_argument('--simee')
    p.add_argument('--quick', action='store_true')
    p.add_argument('--no-quiet-gate', action='store_true', help='skip the quiet-host gate (a smoke run; its numbers are not published)')
    p.add_argument('--out', default=os.path.join(REPO, 'bench', 'results'))
    a = p.parse_args()
    if not shutil.which('adb'):
        print('android-mem.py: skipped: no adb on PATH', file=sys.stderr)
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
    sdk = adb(a.serial, 'shell', 'getprop', 'ro.build.version.sdk').strip()
    build = adb(a.serial, 'shell', 'getprop', 'ro.build.type').strip()
    sockdir = tempfile.mkdtemp(prefix='sm.', dir='/tmp')
    cleanups.append(lambda: shutil.rmtree(sockdir, ignore_errors=True))
    samples = []
    for r in range(1, rounds + 1):
        path = os.path.join(sockdir, 'simee.sock')
        if os.path.exists(path):
            os.unlink(path)
        srv = serve(simee, path, os.path.join(sockdir, 'state'))
        c = Client(path)
        if a.component:
            adb(a.serial, 'shell', 'am', 'start', '-W', '-n', a.component)
            time.sleep(3)
        try:
            for metric, value in run_round(c, a.device, a.serial, a.bundle, n):
                log(f'round {r} {metric}={value}')
                samples.append({'round': r, 'arm': 'simee', 'metric': metric, 'value': value, 'load1': round(os.getloadavg()[0], 2)})
        except RuntimeError as e:
            log(f'round {r}: {e}')
            samples.append({'round': r, 'arm': 'simee', 'metric': 'error', 'value': 'failed', 'load1': None})
        c.close()
        stop(srv)
    if not samples:
        return 1
    out = os.path.join(a.out, f'android-mem-{time.strftime("%Y%m%d-%H%M%S")}.json')
    print(summarize.finish('android-mem', samples, host_start, summarize.host(), out, ' '.join(sys.argv[1:]), ['simee'],
                           f'API {sdk} {build}, {a.bundle}; median of {n} round trips per method and round, one connection.'))
    return 0


if __name__ == '__main__':
    sys.exit(main())
