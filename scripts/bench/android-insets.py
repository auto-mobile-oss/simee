#!/usr/bin/env python3
"""What the native reader's read of the window manager's dump costs (#4587 item 3): `observe` with and without `insets`.

    python3 -I scripts/bench/android-insets.py --device AVD --serial emulator-PORT --without SIMEE
        [--calls N] [--window S] [--rounds N] [--simee BIN] [--quick] [--no-quiet-gate] [--out DIR]

The reader reads the dump on every capture and no option leaves it out, so --without names a simee built
with a dex that skips it: scripts/bench/android-insets-without.sh builds one. --simee is this checkout's.

Runs against a booted Android device you name (it creates, boots and deletes nothing), with
android-idle-criteria.py's test app. Each arm gets its own `simee serve` per round, the order alternating
by round, after one uncounted observe:

  idle screen   --calls (default 20) `observe`s, nothing moving
  animating     the app redraws every frame and `observe` is called 5 times a second for --window s
                (default 30), as a watch does: system_server's CPU over the window and the app's janky frames

A run whose arm has `insets` in its answer when it shouldn't, or lacks them when it should, is an error.
Smallest answers are not compared: the tree is the same but for `insets`.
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


criteria = load('android-idle-criteria')
life, summarize, log = criteria.life, criteria.summarize, criteria.log
PACKAGE = criteria.PACKAGE
WITH, WITHOUT = 'with the dump', 'without'
PACE_S = 0.2
TICKS_PER_S = 100  # Android's USER_HZ


def has_insets(v):
    if isinstance(v, dict):
        return 'insets' in v or any(has_insets(x) for x in v.values())
    return isinstance(v, list) and any(has_insets(x) for x in v)


def cpu_ticks(serial, pid):
    # utime and stime, counted after the command's closing parenthesis.
    fields = life.adb(serial, 'shell', 'cat', f'/proc/{pid}/stat').rsplit(')', 1)[1].split()
    return int(fields[11]) + int(fields[12])


def janky(serial):
    out = subprocess.run(['adb', '-s', serial, 'shell', 'dumpsys', 'gfxinfo', PACKAGE], capture_output=True, text=True, timeout=60).stdout
    for line in out.splitlines():
        if line.startswith('Janky frames:'):
            return float(line.split('(')[1].split('%')[0])
    raise RuntimeError('no "Janky frames" line in dumpsys gfxinfo')


def run_arm(c, a, want, n, window):
    def observe():
        t = time.monotonic()
        r = c.call('observe', device=a.device, backend='native')
        ms = (time.monotonic() - t) * 1000
        if has_insets(r) != want:
            raise RuntimeError(f'observe {"lacks" if want else "has"} insets, so this is not the arm it says')
        return ms

    life.adb(a.serial, 'shell', 'am', 'start', '-W', '-S', '-n', f'{PACKAGE}/.Main')
    time.sleep(3)
    observe()
    yield 'observe, idle screen, ms', round(statistics.median(observe() for _ in range(n)), 2)
    life.adb(a.serial, 'shell', 'am', 'start', '-W', '-S', '-n', f'{PACKAGE}/.Main', '--ez', 'spin', 'true')
    time.sleep(3)
    pid = life.adb(a.serial, 'shell', 'pidof', 'system_server').strip()
    life.adb(a.serial, 'shell', 'dumpsys', 'gfxinfo', PACKAGE, 'reset')
    c0, start = cpu_ticks(a.serial, pid), time.monotonic()
    times = []
    while time.monotonic() - start < window:
        t = time.monotonic()
        times.append(observe())
        time.sleep(max(0, PACE_S - (time.monotonic() - t)))
    wall = time.monotonic() - start
    yield 'system_server CPU, animating, % of a core', round(100 * (cpu_ticks(a.serial, pid) - c0) / TICKS_PER_S / wall, 2)
    yield 'observe, animating, ms', round(statistics.median(times), 2)
    yield 'observes a second, animating', round(len(times) / wall, 2)
    yield 'app janky frames, %', janky(a.serial)


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--device', required=True, help='the booted AVD, as simee names it')
    p.add_argument('--serial', required=True, help='its adb serial, emulator-PORT')
    p.add_argument('--without', required=True, help='a simee whose reader skips the dump (android-insets-without.sh)')
    p.add_argument('--simee', help='simee binary (default: a release build of this checkout)')
    p.add_argument('--calls', type=int, default=0, help='observes of the idle screen per round (20; 5 with --quick)')
    p.add_argument('--window', type=int, default=0, help='seconds of observes while animating (30; 5 with --quick)')
    p.add_argument('--rounds', type=int, default=5)
    p.add_argument('--quick', action='store_true', help='one short round: a smoke test, not a number to publish')
    p.add_argument('--no-quiet-gate', action='store_true', help='run without the quiet-host gate (a smoke run; its numbers are not published)')
    p.add_argument('--out', default=os.path.join(REPO, 'bench', 'results'))
    a = p.parse_args()
    if not shutil.which('adb'):
        print('android-insets.py: skipped: no adb on PATH', file=sys.stderr)
        return 3
    rounds = 1 if a.quick else a.rounds
    n = a.calls or (5 if a.quick else 20)
    window = a.window or (5 if a.quick else 30)
    summarize.quiet_gate(a.no_quiet_gate, targets=(a.device, a.serial))
    host_start = summarize.host()
    simee = a.simee
    if not simee:
        log('building target/release/simee')
        subprocess.run(['cargo', 'build', '-q', '--release', '-p', 'simee'], cwd=REPO, check=True)
        simee = os.path.join(REPO, 'target', 'release', 'simee')
    builds = {WITH: simee, WITHOUT: os.path.abspath(a.without)}
    workdir = tempfile.mkdtemp(prefix='sn.', dir='/tmp')
    life.cleanups.append(lambda: shutil.rmtree(workdir, ignore_errors=True))
    apk = criteria.build_app(workdir)
    life.cleanups.append(lambda: subprocess.run(['adb', '-s', a.serial, 'shell', 'pm', 'uninstall', PACKAGE], capture_output=True))
    life.adb(a.serial, 'install', '-r', apk)
    sdk = life.adb(a.serial, 'shell', 'getprop', 'ro.build.version.sdk').strip()
    samples, failed = [], False
    for r in range(1, rounds + 1):
        for arm in (WITH, WITHOUT) if r % 2 else (WITHOUT, WITH):
            path = os.path.join(workdir, 'simee.sock')
            if os.path.exists(path):
                os.unlink(path)
            srv = life.serve(builds[arm], path, os.path.join(workdir, 'state'))
            c = life.Client(path)
            try:
                for metric, value in run_arm(c, a, arm == WITH, n, window):
                    log(f'round {r} {arm} {metric}={value}')
                    samples.append({'round': r, 'arm': arm, 'metric': metric, 'value': value, 'load1': round(os.getloadavg()[0], 2)})
            except RuntimeError as e:
                log(f'round {r} {arm}: {e}')
                failed = True
                samples.append({'round': r, 'arm': arm, 'metric': 'error', 'value': 'failed', 'load1': None})
            c.close()
            life.stop(srv)
    out = os.path.join(a.out, f'android-insets-{time.strftime("%Y%m%d-%H%M%S")}.json')
    print(summarize.finish('android-insets', samples, host_start, summarize.host(), out, ' '.join(sys.argv[1:]), [WITH, WITHOUT],
                           f'API {sdk}, native reader; {n} observes of an idle screen, then observes at {1 / PACE_S:.0f} a second '
                           f'for {window} s while the app redraws every frame.'))
    return 1 if failed else 0


if __name__ == '__main__':
    sys.exit(main())
