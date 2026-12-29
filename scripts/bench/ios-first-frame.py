#!/usr/bin/env python3
"""One arm of one round of ios-first-frame.sh. Prints "MEASURE<tab>VALUE" lines; a value that couldn't be had is `failed`.

  ios-first-frame.py host SIMEE APP IOS_VERSION DIR
  ios-first-frame.py sim SIMCTL UDID BUNDLE_ID DIR

Two starts each: one for the first frame and the memory, one for the picture. The clock is CLOCK_UPTIME_RAW, which the
app reads too, from just before the command that starts it.
"""
import json
import os
import re
import signal
import subprocess
import sys
import time

FRAME = re.compile(r'first-frame ns=(\d+) own_ms=(-?\d+) screen=(\d+x\d+) wrong=(.*)')
# When the memory is read, from the start: the first frame is long there, and nothing is being started any more.
HOLD_S = 4
SCREEN = '1206x2622'
UNSEEN = 'failed'


def clock():
    return time.clock_gettime_ns(time.CLOCK_UPTIME_RAW)


def say(measure, value):
    print(f'{measure}\t{value}')


def complain(text):
    print(text, file=sys.stderr)


def frame(text, t0):
    """Seconds from t0 to the first frame that the app told of, checked, or None."""
    m = FRAME.search(text)
    if not m or m[4] or m[3] != SCREEN:
        complain(f'no first frame: {m[0] if m else text[-600:]}')
        return None
    s = (int(m[1]) - t0) / 1e9
    say('command to first frame, s', f'{s:.3f}')
    say('app process to first frame, s', f'{int(m[2]) / 1000:.3f}')
    return s


def table():
    out = subprocess.run(['ps', '-Awwo', 'pid=,ppid=,args='], capture_output=True, text=True, timeout=20).stdout
    rows = [line.split(None, 2) for line in out.splitlines()]
    return {int(r[0]): (int(r[1]), r[2]) for r in rows if len(r) == 3}


def under(procs, root):
    found = [root]
    for p in found:
        found += [c for c, (parent, _) in procs.items() if parent == p]
    return found


def footprint(pids):
    """MB of dirty memory of these processes, shared pages once: what `footprint` sums up."""
    if not pids:
        return UNSEEN
    out = subprocess.run(['footprint', '--noCategories', *map(str, pids)], capture_output=True, text=True, timeout=60).stdout
    m = re.search(r'Summary Footprint:\s+([\d.]+) (KB|MB|GB)', out) or re.search(r'Footprint:\s+([\d.]+) (KB|MB|GB)', out)
    if not m:
        complain(f'footprint said: {out[-300:]}')
        return UNSEEN
    return f'{float(m[1]) * {"KB": 1 / 1024, "MB": 1, "GB": 1024}[m[2]]:.1f}'


def memory(app, everything):
    say('memory of the app process, MB', footprint(app))
    say('memory of all it runs on, MB', footprint(everything))
    say('processes', len(everything))
    if len(everything) < 10:
        names = subprocess.run(['ps', '-o', 'ucomm=', '-p', ','.join(map(str, everything))], capture_output=True, text=True, timeout=20)
        complain(f'  counted: {", ".join(names.stdout.split())}')


def is_green(png):
    """Whether the middle of the picture is the app's green. A simulator's picture is in the display's colors."""
    bmp = png + '.bmp'
    subprocess.run(['sips', '-c', '2', '2', '-s', 'format', 'bmp', png, '--out', bmp], capture_output=True, timeout=30)
    try:
        with open(bmp, 'rb') as f:
            data = f.read()
    except OSError:
        return False
    at = int.from_bytes(data[10:14], 'little')
    b, g, r = data[at:at + 3]
    return g > 200 and g > r + 80 and g > b + 80


def host(simee, app, version, folder):
    env = dict(os.environ, SIMEE_IN_PROCESS='1')
    start = [simee, 'host-app', app, '--runtime', version, '--json', '--timeout-s', '60']

    # A finger held still at the lower edge keeps the app there while its memory is read.
    t0 = clock()
    run = subprocess.Popen([*start, '--step', f'swipe 600,2300 600,2300 {(HOLD_S + 3) * 1000}'], env=env, stdout=subprocess.PIPE, text=True)
    time.sleep(HOLD_S)
    procs = table()
    everything = [p for p in under(procs, run.pid) if p in procs]
    program = os.path.realpath(os.path.join(app, 'FirstFrame'))
    memory([p for p in everything if procs[p][1].split(' ')[0] == program], everything)
    out, _ = run.communicate(timeout=60)
    answer = json.loads(out)
    if not answer.get('sandboxed'):
        sys.exit('the app ran without its sandbox: nothing is measured that way')
    if answer.get('status') != 'done':
        complain(f"host-app: {answer.get('status')} {answer.get('error')}")
    frame(answer.get('output') or '', t0) or say('command to first frame, s', UNSEEN)

    png = os.path.join(folder, 'host.png')
    t0 = clock()
    done = subprocess.run([*start, '--step', f'screenshot {png}'], env=env, capture_output=True, text=True, timeout=90)
    took = (clock() - t0) / 1e9
    say('command to a picture of the app, s', f'{took:.3f}' if done.returncode == 0 and is_green(png) else UNSEEN)


def sim(simctl, udid, bundle, folder):
    launch = [simctl, 'launch', '--terminate-running-process']

    def stop(going):
        subprocess.run([simctl, 'terminate', udid, bundle], capture_output=True, timeout=60)
        going.wait(timeout=60)
        time.sleep(1)

    # --console: simctl's --stdout=PATH makes no file on this Mac. The app takes the time itself, so what simctl does after the
    # launch isn't in it.
    said = os.path.join(folder, 'sim.out')
    with open(said, 'w') as out:
        t0 = clock()
        going = subprocess.Popen([*launch, '--console', udid, bundle], stdout=out)
    time.sleep(HOLD_S)
    with open(said) as f:
        text = f.read()
    m = re.search(re.escape(bundle) + r': (\d+)', text)
    procs = table()
    # The console may tell of the app only at the end, so the device's own copy of the program is looked for too.
    root = [p for p, (_, args) in procs.items() if args.split(' ')[0].endswith('launchd_sim') and f'/{udid}/' in args]
    everything = under(procs, root[0]) if root else []
    app = [p for p in everything if (m and p == int(m[1])) or procs[p][1].endswith('/FirstFrame.app/FirstFrame')]
    memory(app, everything)
    frame(text, t0) or say('command to first frame, s', UNSEEN)
    stop(going)

    # Pictures one after the other from the start on; the first with the app in it counts, by the time it was finished.
    shots = []
    t0 = clock()
    going = subprocess.Popen([*launch, udid, bundle], stdout=subprocess.DEVNULL)
    while (clock() - t0) / 1e9 < HOLD_S:
        png = os.path.join(folder, f'sim-{len(shots)}.png')
        subprocess.run([simctl, 'io', udid, 'screenshot', png], capture_output=True, timeout=30)
        shots.append((png, (clock() - t0) / 1e9))
    seen = [s for png, s in shots if is_green(png)]
    # Were it there from the first picture on, it would be the last start's.
    say('command to a picture of the app, s', f'{seen[0]:.3f}' if seen and len(seen) < len(shots) else UNSEEN)
    complain(f'  {len(shots)} pictures, {len(shots) - len(seen)} before the app')
    stop(going)


def main():
    arms = {'host': host, 'sim': sim}
    if len(sys.argv) != 6 or sys.argv[1] not in arms:
        sys.exit(__doc__)
    signal.alarm(150)
    arms[sys.argv[1]](*sys.argv[2:])


main()
