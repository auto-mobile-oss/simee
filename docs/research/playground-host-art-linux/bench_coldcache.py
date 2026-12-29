"""Start after the OS page cache is dropped (`echo 3 > /proc/sys/vm/drop_caches`, needs root), with and without reading the run's files
first. "prewarm" reads the runtime, framework and layoutlib trees, the system image's framework is already extracted, and the APK, once,
which is what a ready-ahead step could do at login or install time.

    python3 -I bench_coldcache.py --simee BIN --apk APK --sdk DIR --rounds 4 --out result.json
"""
import argparse
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402

ap = argparse.ArgumentParser()
for k in ('simee', 'apk', 'sdk', 'out'):
    ap.add_argument('--' + k, required=True)
ap.add_argument('--rounds', type=int, default=4)
a = ap.parse_args()
env = h.env_for(a.sdk)
env['SIMEE_IN_PROCESS'] = '1'


def drop():
    subprocess.run(['sync'], check=True)
    open('/proc/sys/vm/drop_caches', 'w').write('3\n')


def prewarm():
    t = time.perf_counter()
    for root, _, files in os.walk(os.path.join(a.sdk, 'simee/host-art')):
        for f in files:
            with open(os.path.join(root, f), 'rb') as fh:
                while fh.read(1 << 20):
                    pass
    with open(a.apk, 'rb') as fh:
        while fh.read(1 << 20):
            pass
    return time.perf_counter() - t


runs = []
for rnd in range(a.rounds):
    for case in (('cold-cache', False), ('cold-cache+prewarm', True)) if rnd % 2 == 0 else (('cold-cache+prewarm', True), ('cold-cache', False)):
        drop()
        pre = prewarm() if case[1] else 0
        t0s, st0, _ = h.cpu_stat()
        w0 = time.perf_counter()
        p = subprocess.run([a.simee, 'host-app', a.apk, '--no-sandbox', '--json'], env=env, capture_output=True, text=True)
        wall = time.perf_counter() - w0
        ans = json.loads(p.stdout) if p.stdout.strip().startswith('{') else {}
        runs.append({'round': rnd, 'case': case[0], 'prewarm_s': round(pre, 2), 'wall_s': round(wall, 3), 'status': ans.get('status'), 'steal_jiffies': h.cpu_stat()[1] - st0})
        print(runs[-1], flush=True)
json.dump({'machine': h.machine(), 'runs': runs}, open(a.out, 'w'), indent=1)
