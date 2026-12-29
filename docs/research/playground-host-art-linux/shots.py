"""A screenshot of every screen explore.py reached: its path replayed, then `screenshot FILE`.

    python3 -I shots.py --simee BIN --apk APK --sdk DIR --explore explore.json --out DIR
"""
import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402

ap = argparse.ArgumentParser()
for k in ('simee', 'apk', 'sdk', 'explore', 'out'):
    ap.add_argument('--' + k, required=True)
a = ap.parse_args()
os.makedirs(a.out, exist_ok=True)
screens = json.load(open(a.explore))['screens']
server = h.Server(os.path.abspath(a.simee), os.path.join(a.out, 'serve'), h.env_for(a.sdk))
rows = []
for s in screens:
    png = os.path.abspath(os.path.join(a.out, s['sig'] + '.png'))
    r, _, m = server.call('host_app', {'apk': a.apk, 'sandbox': False, 'steps': s['path'] + [f'screenshot {png}'], 'timeout_s': 180}, measure=False)
    last = (r.get('steps') or [{}])[-1]
    rows.append({'sig': s['sig'], 'depth': s['depth'], 'status': r.get('status'), 'ok': last.get('ok'), 'screenshot_ms': last.get('ms'),
                 'bytes': os.path.getsize(png) if os.path.exists(png) else None, 'texts': s['texts'][:8]})
    print(rows[-1]['sig'], rows[-1]['status'], rows[-1]['screenshot_ms'], rows[-1]['bytes'], flush=True)
server.stop()
json.dump(rows, open(os.path.join(a.out, 'shots.json'), 'w'), indent=1)
