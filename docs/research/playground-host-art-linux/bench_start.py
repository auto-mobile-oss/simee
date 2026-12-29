"""Time to the first drawn screen, CPU, memory: arms run interleaved, N rounds, each in a server of its own that stays up.

    python3 -I bench_start.py --simee BIN --arms arms.json --rounds 7 --out result.json [--steps 'observe' ...] [--warm 1]

arms.json: [{"name": "baseline", "sdk": DIR, "apk": PATH, "env": {"K": "V"}, "params": {"extra": "host_app params"}}]
Every run is recorded (nothing is dropped): wall, children CPU, steal, peak RSS, the spans' phases, and `status`.
`--warm` runs per arm come first and are kept apart as "warmup" (the first run of a copy of an APK is not a later run).
"""
import argparse
import json
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402


def phases(spans):
    """Where the call's time went, from its spans (ms from the request's start)."""
    t0 = min(s['start_ns'] for s in spans)
    ms = lambda ns: round((ns - t0) / 1e6, 1)  # noqa: E731
    first = lambda name, proc=None: next((s for s in spans if s['name'] == name and s.get('process') == proc), None)  # noqa: E731
    dur = lambda s: round((s['end_ns'] - s['start_ns']) / 1e6, 1) if s else None  # noqa: E731
    out = {}
    for key, name, proc in [('copy', 'start.mappable_copy', None), ('check', 'start.check', None), ('runtime', 'start.runtime', None),
                            ('framework_host', 'start.framework', None), ('native_host', 'start.native', None), ('stubs', 'start.stubs', None),
                            ('framework_app', 'framework', 'app'), ('configuration', 'configuration', 'app'), ('parse_apk', 'parse_apk', 'app'),
                            ('bind_application', 'bind_application', 'app'), ('launch_activity', 'launch_activity', 'app')]:
        out[key + '_ms'] = dur(first(name, proc))
    spawn = first('spawn')
    runner = first('runner', 'app')
    if spawn and runner:
        out['art_start_ms'] = round((runner['start_ns'] - spawn['end_ns']) / 1e6, 1)
    if runner:
        out['runner_ms'] = dur(runner)
    trav = first('traversal', 'app')
    settle = first('settle', 'app')
    if trav:
        out['first_frame_at_ms'] = ms(trav['end_ns'])
    if settle:
        out['settled_at_ms'] = ms(settle['end_ns'])
    # Host ART's own time: the process span, with the request's end
    req = first('request')
    out['request_ms'] = dur(req)
    out['app_cpu_ms'] = round(max((s.get('process_cpu_ns', 0) for s in spans if s.get('process') == 'app'), default=0) / 1e6, 1)
    out['host_cpu_ms'] = round(sum(s['cpu_ns'] for s in spans if s['name'] == 'request') / 1e6, 1)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--simee', required=True)
    ap.add_argument('--arms', required=True)
    ap.add_argument('--rounds', type=int, default=7)
    ap.add_argument('--warm', type=int, default=1)
    ap.add_argument('--steps', action='append')
    ap.add_argument('--out', required=True)
    ap.add_argument('--timeout', type=int, default=180)
    a = ap.parse_args()
    arms = json.load(open(a.arms))
    steps = a.steps if a.steps is not None else ['observe']
    work = os.path.splitext(os.path.abspath(a.out))[0] + '.work'
    servers = {}
    for arm in arms:
        env = h.env_for(arm['sdk'])
        env.update(arm.get('env', {}))
        servers[arm['name']] = h.Server(os.path.abspath(a.simee), os.path.join(work, arm['name']), env)
    runs = []

    def one(arm, rnd, kind):
        params = {'apk': arm['apk'], 'sandbox': False, 'steps': steps, 'timeout_s': a.timeout}
        params.update(arm.get('params', {}))
        r, spans, m = servers[arm['name']].call('host_app', params)
        rec = {'arm': arm['name'], 'round': rnd, 'kind': kind, 'status': r.get('status'), 'ok': r.get('ok'), 'error': r.get('error'),
               'exact': r.get('exact'), 'start_ms': r.get('start_ms'), 'duration_ms': r.get('duration_ms'), **m,
               'steps_ms': [s.get('ms') for s in r.get('steps', [])], 'steps_ok': [s.get('ok') for s in r.get('steps', [])],
               'stood_in': len(r.get('stood_in', []))}
        if spans:
            rec['phases'] = phases(spans)
            rec['spans'] = [s for s in spans if s.get('process') != 'app' or s['name'] in ('Choreographer#doFrame -1', 'traversal', 'draw', 'step', 'settle')]
        runs.append(rec)
        print(f"{arm['name']:>14} r{rnd} {kind:6} status={rec['status']} wall={m['wall_s']:.2f}s cpu={m['children_cpu_s']}s steal={m['steal_jiffies']} rss={m['peak_rss_kib']}KiB first_frame={rec.get('phases', {}).get('first_frame_at_ms')}", flush=True)

    for w in range(a.warm):
        for arm in arms:
            one(arm, -1 - w, 'warmup')
    for rnd in range(a.rounds):
        order = arms[rnd % len(arms):] + arms[:rnd % len(arms)]  # the order turns with the round
        for arm in order:
            one(arm, rnd, 'run')
    for s in servers.values():
        s.stop()
    json.dump({'machine': h.machine(), 'steps': steps, 'arms': arms, 'runs': runs}, open(a.out, 'w'), indent=1)
    for arm in arms:
        rs = [r for r in runs if r['arm'] == arm['name'] and r['kind'] == 'run']
        for key in ('wall_s', 'children_cpu_s', 'peak_rss_kib'):
            xs = [r[key] for r in rs]
            print(f"{arm['name']:>14} {key}: median {h.median(xs):.2f} min {min(xs):.2f} max {max(xs):.2f}")


if __name__ == '__main__':
    main()
