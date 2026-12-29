"""Time per step by kind, CPU and memory over a tour of the Playground, and the time to produce each drawn frame.

    python3 -I bench_steps.py --simee BIN --arms arms.json --rounds 7 --out result.json [--arm-env K=V ...]

host ART draws only inside a step: after each 8 ms turn of the app's main loop `draw()` records the dirty windows
(Screen.kt `frame`, span `draw`); a screenshot is the only step that renders pixels. So there is no frame rate. A "frame" here is one
`Choreographer#doFrame` span plus the `draw` span after it; the table counts those over 16.7 ms and says so.
"""
import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402

LIST = ['tap Demos', 'tap Open List']
TOUR = [
    'observe',
    'tap Skip', 'tap Continue as Guest', 'tap 630,400', 'tap Basic Text Field', 'text hello', 'hold Email',
    'tap 403,2169', 'tap 848,1353',
    'swipe 540,1900 540,600 300', 'swipe 540,1900 540,600 300', 'swipe 540,600 540,1900 300', 'swipe 540,1900 540,600 80',
    'screenshot @PNG@', 'back', 'observe', 'back',
]


def kind(step):
    return step.split()[0]


def frames(spans, step_windows):
    """Per step: durations (ms) of each frame (doFrame + the draw span after it) and the gaps between drawn frames."""
    app = sorted((s for s in spans if s.get('process') == 'app'), key=lambda s: s['start_ns'])
    out = []
    for lo, hi in step_windows:
        inside = [s for s in app if lo <= s['start_ns'] <= hi]
        dos = [s for s in inside if s['name'].startswith('Choreographer#doFrame')]
        draws = [s for s in inside if s['name'] == 'draw']
        costs = []
        for d in draws:
            before = [x for x in dos if x['end_ns'] <= d['start_ns'] + 1_000_000 and d['start_ns'] - x['end_ns'] < 20_000_000]
            c = (d['end_ns'] - d['start_ns']) + (before[-1]['end_ns'] - before[-1]['start_ns'] if before else 0)
            costs.append(round(c / 1e6, 2))
        gaps = [round((b['start_ns'] - a['end_ns']) / 1e6, 2) for a, b in zip(draws, draws[1:])]
        out.append({'frames': costs, 'gaps_ms': gaps, 'dofr_ms': [round((x['end_ns'] - x['start_ns']) / 1e6, 2) for x in dos]})
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--simee', required=True)
    ap.add_argument('--arms', required=True, help='bench_start.py\'s arms.json: the tour runs in each arm, interleaved by round')
    ap.add_argument('--rounds', type=int, default=7)
    ap.add_argument('--out', required=True)
    a = ap.parse_args()
    arms = json.load(open(a.arms))
    work = os.path.splitext(os.path.abspath(a.out))[0] + '.work'
    servers = {}
    for arm in arms:
        env = h.env_for(arm['sdk'])
        env.update(arm.get('env', {}))
        servers[arm['name']] = h.Server(os.path.abspath(a.simee), os.path.join(work, arm['name']), env)
    png = os.path.join(work, 'tour.png')
    steps = [s.replace('@PNG@', png) for s in TOUR]
    runs = []
    plan = [(-1, arm) for arm in arms] + [(rnd, arms[(i + rnd) % len(arms)]) for rnd in range(a.rounds) for i in range(len(arms))]
    for rnd, arm in plan:
        r, spans, m = servers[arm['name']].call('host_app', {'apk': arm['apk'], 'sandbox': False, 'steps': steps, 'timeout_s': 240})
        stepspans = sorted((s for s in spans if s.get('process') == 'app' and s['name'] == 'step'), key=lambda s: s['start_ns'])
        done = r.get('steps', [])
        # the first `step` span is the settle for the start; the rest follow the steps in order
        windows = [(s['start_ns'], s['end_ns']) for s in stepspans[-len(done):]] if len(stepspans) >= len(done) else []
        fr = frames(spans, windows) if windows else []
        rec = {'arm': arm['name'], 'round': rnd, 'kind': 'warmup' if rnd < 0 else 'run', 'status': r.get('status'), 'start_ms': r.get('start_ms'),
               'duration_ms': r.get('duration_ms'), **m, 'exact': r.get('exact'),
               'steps': [{'step': st['step'].replace(png, 'PNG'), 'kind': kind(st['step']), 'ok': st['ok'], 'ms': st['ms'], **(fr[i] if i < len(fr) else {})}
                         for i, st in enumerate(done)]}
        runs.append(rec)
        print(arm['name'], rnd, rec['status'], f"wall {m['wall_s']:.1f}s cpu {m['children_cpu_s']}s rss {m['peak_rss_kib']} steps ok {sum(s['ok'] for s in rec['steps'])}/{len(steps)}", flush=True)
    for srv in servers.values():
        srv.stop()
    json.dump({'machine': h.machine(), 'tour': TOUR, 'runs': runs}, open(a.out, 'w'), indent=1)


main()
