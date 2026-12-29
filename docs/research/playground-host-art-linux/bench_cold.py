"""First runs: what a run costs when nothing is kept, when only the APK's copy is missing, and the next run.

    python3 -I bench_cold.py --simee BIN --apk APK --sdk DIR --rounds 3 --out result.json

A private SDK per round (symlinks to the system image, a copy of the installed runtime and layoutlib) so no cache is shared:
  first-ever   `simee/host-art/framework` and `host-app` (the compiled native half, the APK copy) are gone
  first-of-apk only `host-app/apks` is gone (a new APK, the framework and native half kept)
  later        the run after either, same server
Each is host_app with one `observe` step, in a new `simee serve`; the OS page cache stays warm (cold disk is not measured).
"""
import argparse
import json
import os
import shutil
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402
from bench_start import phases  # noqa: E402


def private(sdk, to):
    shutil.rmtree(to, ignore_errors=True)
    os.makedirs(os.path.join(to, 'simee'))
    os.symlink(os.path.join(sdk, 'system-images'), os.path.join(to, 'system-images'))
    shutil.copytree(os.path.join(sdk, 'simee/host-art'), os.path.join(to, 'simee/host-art'), symlinks=True)
    return to


def main():
    ap = argparse.ArgumentParser()
    for k in ('simee', 'apk', 'sdk', 'out'):
        ap.add_argument('--' + k, required=True)
    ap.add_argument('--rounds', type=int, default=3)
    a = ap.parse_args()
    work = os.path.splitext(os.path.abspath(a.out))[0] + '.work'
    runs = []
    for rnd in range(a.rounds):
        for case in ('first-ever', 'first-of-apk'):
            sdk = private(a.sdk, os.path.join(work, 'sdk'))
            art = os.path.join(sdk, 'simee/host-art')
            if case == 'first-ever':
                shutil.rmtree(os.path.join(art, 'framework'))
                shutil.rmtree(os.path.join(art, 'host-app'))
            else:
                shutil.rmtree(os.path.join(art, 'host-app/apks'))
            server = h.Server(os.path.abspath(a.simee), os.path.join(work, 'srv'), h.env_for(sdk))
            for which in (case, 'later', 'later'):
                r, spans, m = server.call('host_app', {'apk': a.apk, 'sandbox': False, 'steps': ['observe'], 'timeout_s': 300})
                rec = {'round': rnd, 'case': which, 'after': case, 'status': r.get('status'), 'start_ms': r.get('start_ms'),
                       'duration_ms': r.get('duration_ms'), **m, 'phases': phases(spans) if spans else None}
                runs.append(rec)
                print(rnd, which, rec['status'], f"wall {m['wall_s']:.2f}s cpu {m['children_cpu_s']} steal {m['steal_jiffies']}", flush=True)
            server.stop()
    shutil.rmtree(os.path.join(work, 'sdk'), ignore_errors=True)
    json.dump({'machine': h.machine(), 'runs': runs}, open(a.out, 'w'), indent=1)


main()
