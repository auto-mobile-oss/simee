"""`simee host-app` as a user runs it: wall time of the command to its end (the CLI's own process, no server), CPU of the whole
process tree (getrusage of waited children) and the largest process's peak RSS (ru_maxrss), steal during the run.

    python3 -I bench_cli.py --simee BIN --apk APK --sdk DIR --rounds 7 --out result.json [--steps 'observe']
"""
import argparse
import json
import os
import resource
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402

ap = argparse.ArgumentParser()
for k in ('simee', 'apk', 'sdk', 'out'):
    ap.add_argument('--' + k, required=True)
ap.add_argument('--rounds', type=int, default=7)
ap.add_argument('--steps', action='append', default=[])
a = ap.parse_args()
env = h.env_for(a.sdk)
env['SIMEE_IN_PROCESS'] = '1'
cmd = [a.simee, 'host-app', a.apk, '--no-sandbox', '--json'] + [x for s in a.steps for x in ('--step', s)]
runs = []
for rnd in range(-1, a.rounds):
    r0 = resource.getrusage(resource.RUSAGE_CHILDREN)
    t0s, st0, b0 = h.cpu_stat()
    w0 = time.perf_counter()
    p = subprocess.run(cmd, env=env, capture_output=True, text=True)
    wall = time.perf_counter() - w0
    r1 = resource.getrusage(resource.RUSAGE_CHILDREN)
    t1s, st1, b1 = h.cpu_stat()
    ans = json.loads(p.stdout) if p.stdout.strip().startswith('{') else {}
    rec = {'round': rnd, 'kind': 'warmup' if rnd < 0 else 'run', 'rc': p.returncode, 'status': ans.get('status'), 'wall_s': round(wall, 3),
           'cpu_user_s': round(r1.ru_utime - r0.ru_utime, 3), 'cpu_sys_s': round(r1.ru_stime - r0.ru_stime, 3),
           'maxrss_kib': r1.ru_maxrss, 'steal_jiffies': st1 - st0, 'total_jiffies': t1s - t0s, 'start_ms': ans.get('start_ms'), 'duration_ms': ans.get('duration_ms')}
    runs.append(rec)
    print(rec, flush=True)
json.dump({'machine': h.machine(), 'cmd': cmd[1:], 'runs': runs}, open(a.out, 'w'), indent=1)
