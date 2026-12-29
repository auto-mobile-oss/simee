"""What an idle step costs, from the difference of two runs: 1 `observe` against 101 (the app has settled, nothing animates), and the
memory at the end of a run (last RSS sampled) against its peak. host ART leaves nothing running between calls, so "idle" means
the steps that ask the app for nothing.

    python3 -I bench_idle.py --simee BIN --apk APK --sdk DIR --rounds 5 --out result.json
"""
import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402

ap = argparse.ArgumentParser()
for k in ('simee', 'apk', 'sdk', 'out'):
    ap.add_argument('--' + k, required=True)
ap.add_argument('--rounds', type=int, default=5)
a = ap.parse_args()
server = h.Server(os.path.abspath(a.simee), os.path.splitext(os.path.abspath(a.out))[0] + '.work', h.env_for(a.sdk))
runs = []
for rnd in range(-1, a.rounds):
    for n in (1, 101) if rnd % 2 == 0 else (101, 1):
        r, _, m = server.call('host_app', {'apk': a.apk, 'sandbox': False, 'steps': ['observe'] * n, 'timeout_s': 120})
        runs.append({'round': rnd, 'kind': 'warmup' if rnd < 0 else 'run', 'observes': n, 'status': r.get('status'), **m})
        print(runs[-1]['observes'], runs[-1]['status'], round(m['wall_s'], 2), m['children_cpu_s'], m['peak_rss_kib'], m['rss_last_kib'], flush=True)
server.stop()
json.dump({'machine': h.machine(), 'runs': runs}, open(a.out, 'w'), indent=1)
