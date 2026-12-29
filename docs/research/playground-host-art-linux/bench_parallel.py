"""Many app runs at once: waves of N concurrent `simee host-app` processes (each its own process tree, no shared server).

    python3 -I bench_parallel.py --simee BIN --arms arms.json --levels 1,2,4,8,12,16 --waves 3 --out result.json [--steps ...]

For each arm and level: `waves` waves of N runs started together. Records the time of each wave, each run's wall time and status,
runs per minute (all runs of the level / total time), the sum of the app processes' RSS at its peak, the lowest MemAvailable,
VM CPU busy and steal over the level. A run whose status isn't `done` is kept and counted as failed. Levels ascend until one fails
more than a quarter of its runs, or the list ends.
"""
import argparse
import json
import os
import subprocess
import sys
import threading
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402


class Mem(threading.Thread):
    def __init__(self):
        super().__init__(daemon=True)
        self.stop_flag, self.peak_rss_kib, self.min_avail_mib, self.peak_procs, self.peak_load = False, 0, 10**9, 0, 0.0

    def run(self):
        while not self.stop_flag:
            tot, n = 0, 0
            for p in os.listdir('/proc'):
                if p.isdigit():
                    try:
                        if os.readlink(f'/proc/{p}/exe').endswith('/dalvikvm64'):
                            for line in open(f'/proc/{p}/status'):
                                if line.startswith('VmRSS:'):
                                    tot += int(line.split()[1])
                                    n += 1
                    except OSError:
                        pass
            self.peak_rss_kib, self.peak_procs = max(self.peak_rss_kib, tot), max(self.peak_procs, n)
            for line in open('/proc/meminfo'):
                if line.startswith('MemAvailable:'):
                    self.min_avail_mib = min(self.min_avail_mib, int(line.split()[1]) // 1024)
            self.peak_load = max(self.peak_load, float(open('/proc/loadavg').read().split()[0]))
            time.sleep(0.1)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--simee', required=True)
    ap.add_argument('--arms', required=True)
    ap.add_argument('--levels', default='1,2,4,8')
    ap.add_argument('--waves', type=int, default=3)
    ap.add_argument('--steps', action='append')
    ap.add_argument('--out', required=True)
    ap.add_argument('--timeout', type=int, default=300)
    a = ap.parse_args()
    arms = json.load(open(a.arms))
    steps = a.steps if a.steps is not None else ['tap Skip', 'tap Continue as Guest', 'screenshot /dev/null']
    steps = [s for s in steps]
    levels = [int(x) for x in a.levels.split(',')]
    results, stopped = [], set()
    tmp = os.path.splitext(os.path.abspath(a.out))[0] + '.work'
    os.makedirs(tmp, exist_ok=True)
    # a screenshot step needs a path that exists: one file per run
    for level in levels:
        for arm in arms:
            if arm['name'] in stopped:
                continue
            env = h.env_for(arm['sdk'])
            env['SIMEE_IN_PROCESS'] = '1'
            mem = Mem()
            mem.start()
            t0s, st0, b0 = h.cpu_stat()
            t0 = time.perf_counter()
            waves, runs = [], []
            for w in range(a.waves + 1):  # wave 0 is the warm-up, kept apart
                procs = []
                ws = time.perf_counter()
                for i in range(level):
                    cmd = [os.path.abspath(a.simee), 'host-app', arm['apk'], '--no-sandbox', '--json', '--timeout-s', str(a.timeout)]
                    for s in steps:
                        cmd += ['--step', s.replace('/dev/null', os.path.join(tmp, f'{arm["name"]}-{level}-{w}-{i}.png'))]
                    procs.append((time.perf_counter(), subprocess.Popen(cmd, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)))
                for st, p in procs:
                    out, err = p.communicate()
                    ans = json.loads(out) if out.strip().startswith('{') else {}
                    runs.append({'wave': w, 'wall_s': round(time.perf_counter() - st, 2), 'rc': p.returncode, 'status': ans.get('status'),
                                 'start_ms': ans.get('start_ms'), 'ok': ans.get('ok'), 'err': (err or ans.get('error') or '')[-200:]})
                waves.append({'wave': w, 'wall_s': round(time.perf_counter() - ws, 2)})
                if w == 0:
                    t0, t0s, st0, b0 = time.perf_counter(), *h.cpu_stat()
                    mem.peak_rss_kib, mem.min_avail_mib, mem.peak_procs = 0, 10**9, 0  # the memory figures are of the measured waves
            total = time.perf_counter() - t0
            t1s, st1, b1 = h.cpu_stat()
            mem.stop_flag = True
            mem.join()
            measured = [r for r in runs if r['wave'] > 0]
            bad = [r for r in measured if r['status'] != 'done']
            rec = {'arm': arm['name'], 'level': level, 'waves': a.waves, 'runs': len(measured), 'failed': len(bad),
                   'runs_per_min': round(len(measured) / total * 60, 2), 'total_s': round(total, 1),
                   'run_wall_s_median': h.median([r['wall_s'] for r in measured]), 'run_wall_s_max': max(r['wall_s'] for r in measured),
                   'wave_wall_s': [w['wall_s'] for w in waves[1:]], 'peak_rss_sum_mib': round(mem.peak_rss_kib / 1024),
                   'peak_rss_per_run_mib': round(mem.peak_rss_kib / 1024 / max(1, mem.peak_procs)), 'peak_procs': mem.peak_procs,
                   'min_mem_available_mib': mem.min_avail_mib, 'cpu_busy_pct': round(100 * (b1 - b0) / max(1, t1s - t0s), 1),
                   'steal_pct': round(100 * (st1 - st0) / max(1, t1s - t0s), 2), 'peak_loadavg': mem.peak_load, 'runs_detail': runs,
                   'warmup_wave_s': waves[0]['wall_s']}
            results.append(rec)
            print({k: v for k, v in rec.items() if k not in ('runs_detail',)}, flush=True)
            if len(bad) * 4 > len(measured):
                stopped.add(arm['name'])
    json.dump({'machine': h.machine(), 'steps': steps, 'arms': arms, 'results': results}, open(a.out, 'w'), indent=1)


main()
