"""CPU time per thread of the app's process, sampled every 20 ms until it exits (the last sample of each thread is kept), for one start.

    python3 -I profile_threads.py --simee BIN --apk APK --sdk DIR --arm baseline --out result.json
"""
import argparse
import json
import os
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402

ap = argparse.ArgumentParser()
for k in ('simee', 'apk', 'sdk', 'out', 'arm'):
    ap.add_argument('--' + k, required=True)
a = ap.parse_args()
server = h.Server(os.path.abspath(a.simee), os.path.splitext(os.path.abspath(a.out))[0] + '.work', h.env_for(a.sdk))
server.call('host_app', {'apk': a.apk, 'sandbox': False, 'steps': ['observe']}, measure=False)  # warm-up
last, stop = {}, False


def poll():
    while not stop:
        for pid, comm in h.descendants(server.process.pid).items():
            if comm != 'dalvikvm64' and not os.path.exists(f'/proc/{pid}/task'):
                continue
            try:
                if not os.readlink(f'/proc/{pid}/exe').endswith('/dalvikvm64'):
                    continue
                for tid in os.listdir(f'/proc/{pid}/task'):
                    raw = open(f'/proc/{pid}/task/{tid}/stat').read()
                    name = raw[raw.index('(') + 1:raw.rindex(')')]
                    f = raw[raw.rindex(')') + 2:].split()
                    last[(pid, tid)] = (name, (int(f[11]) + int(f[12])) / h.TICKS)
            except OSError:
                pass
        time.sleep(0.02)


t = threading.Thread(target=poll, daemon=True)
t.start()
r, _, m = server.call('host_app', {'apk': a.apk, 'sandbox': False, 'steps': ['observe']}, measure=False)
stop = True
t.join()
by = {}
for (pid, tid), (name, cpu) in last.items():
    key = name.rstrip('0123456789 -')  # "Jit thread pool" workers share a name
    by[key] = round(by.get(key, 0) + cpu, 2)
tot = round(sum(by.values()), 2)
print(a.arm, 'status', r.get('status'), 'threads CPU s (sampled, last values):', dict(sorted(by.items(), key=lambda kv: -kv[1])[:12]), 'sum', tot)
json.dump({'arm': a.arm, 'status': r.get('status'), 'threads_cpu_s': by, 'sum_s': tot, 'wall_s': m['wall_s']}, open(a.out, 'w'), indent=1)
server.stop()
