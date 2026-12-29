"""Tables (Markdown) from the result files: `python3 -I summarize.py steps RESULT.json`, `start RESULT.json [--phases]`,
`cold RESULT.json`, `parallel RESULT.json`. Every run is counted; `kind == 'warmup'` runs are listed apart, never dropped."""
import json
import statistics
import sys


def med(xs):
    return statistics.median(xs) if xs else float('nan')


def rng(xs):
    return f'{med(xs):.0f} ({min(xs):.0f}–{max(xs):.0f})' if xs else '–'


def rng2(xs):
    return f'{med(xs):.2f} ({min(xs):.2f}–{max(xs):.2f})' if xs else '–'


def steps(path):
    d = json.load(open(path))
    arms = sorted({r.get('arm', 'baseline') for r in d['runs']}, key=lambda a: (a != 'baseline', a))
    runs = [r for r in d['runs'] if r['kind'] == 'run']
    print(f'`{path}`: {len(runs)} runs of the tour, {len([r for r in d["runs"] if r["kind"] == "warmup"])} warm-up runs kept apart\n')
    kinds = ['observe', 'screenshot', 'tap', 'hold', 'swipe', 'text', 'back']
    print('| step kind (ms per step, median (min–max over all steps of the kind in all runs)) | ' + ' | '.join(arms) + ' |')
    print('|---|' + '---|' * len(arms))
    for k in kinds:
        cells = []
        for a in arms:
            xs = [s['ms'] for r in runs if r.get('arm', 'baseline') == a for s in r['steps'] if s['kind'] == k]
            cells.append(f'{rng(xs)} n={len(xs)}')
        print(f'| {k} | ' + ' | '.join(cells) + ' |')
    print()
    for label, key in (('whole tour wall s', 'wall_s'), ('whole tour CPU s (children)', 'children_cpu_s'), ('peak RSS MiB', 'peak_rss_kib'),
                       ('steal jiffies (10 ms)', 'steal_jiffies')):
        cells = []
        for a in arms:
            xs = [r[key] / (1024 if key == 'peak_rss_kib' else 1) for r in runs if r.get('arm', 'baseline') == a]
            cells.append(rng2(xs) if key != 'steal_jiffies' else f'{sum(xs)} total, max {max(xs)}')
        print(f'| {label} | ' + ' | '.join(cells) + ' |')
    print('\nFrames (doFrame + draw spans, host ART records frames, it does not render them):\n')
    print('| window | ' + ' | '.join(f'{a}: frames, >16.7 ms, max ms, median gap ms' for a in arms) + ' |')
    print('|---|' + '---|' * len(arms))
    groups = {'swipes in the list (4 steps)': lambda s: s['kind'] == 'swipe', 'screen changes (tap, back)': lambda s: s['kind'] in ('tap', 'back') and s['frames'] if False else s['kind'] in ('tap', 'back')}
    for name, pred in groups.items():
        cells = []
        for a in arms:
            fr, gaps = [], []
            for r in runs:
                if r.get('arm', 'baseline') != a:
                    continue
                for s in r['steps']:
                    if pred(s):
                        fr += s.get('frames', [])
                        gaps += s.get('gaps_ms', [])
            cells.append(f'{len(fr)}, {sum(x > 16.7 for x in fr)}, {max(fr) if fr else 0:.0f}, {med(gaps):.1f}')
        print(f'| {name} | ' + ' | '.join(cells) + ' |')


def start(path, show_phases=False):
    d = json.load(open(path))
    arms = [a['name'] for a in d['arms']]
    runs = [r for r in d['runs'] if r['kind'] == 'run']
    print(f'`{path}`: {len(runs)} runs ({len(runs) // len(arms)} per arm, interleaved), steps {d["steps"]}, warm-up runs kept apart: {len(d["runs"]) - len(runs)}\n')
    bad = [r for r in d['runs'] if r['status'] != 'done']
    print('runs whose status is not `done`:', [(r['arm'], r['round'], r['status']) for r in bad] or 'none', '\n')
    print('| metric: median (min–max) | ' + ' | '.join(arms) + ' |')
    print('|---|' + '---|' * len(arms))
    rows = [('wall s (client)', lambda r: r['wall_s'], rng2), ('start_ms (simee)', lambda r: r['start_ms'], rng), ('duration_ms (simee)', lambda r: r['duration_ms'], rng),
            ('first frame done, ms after request', lambda r: r['phases']['first_frame_at_ms'], rng), ('settled, ms after request', lambda r: r['phases']['settled_at_ms'], rng),
            ('CPU s, whole process tree', lambda r: r['children_cpu_s'], rng2), ('peak RSS MiB', lambda r: r['peak_rss_kib'] / 1024, rng),
            ('steal, 10 ms ticks (sum)', lambda r: r['steal_jiffies'], lambda xs: str(int(sum(xs))))]
    if show_phases:
        for k in ('copy_ms', 'art_start_ms', 'runner_ms', 'framework_app_ms', 'parse_apk_ms', 'bind_application_ms', 'launch_activity_ms'):
            rows.append((k, lambda r, k=k: r['phases'][k], rng))
    for name, f, fmt in rows:
        print(f'| {name} | ' + ' | '.join(fmt([f(r) for r in runs if r['arm'] == a and r.get('phases') and f(r) is not None]) for a in arms) + ' |')


def cold(path):
    d = json.load(open(path))
    print(f'`{path}`\n\n| case | runs | wall s | start_ms | CPU s | stubs ms | art start ms |\n|---|---|---|---|---|---|---|')
    for case in ('first-ever', 'first-of-apk', 'later'):
        rs = [r for r in d['runs'] if r['case'] == case]
        print(f'| {case} | {len(rs)} | {rng2([r["wall_s"] for r in rs])} | {rng([r["start_ms"] for r in rs])} | {rng2([r["children_cpu_s"] for r in rs])} | '
              f'{rng([r["phases"]["stubs_ms"] for r in rs])} | {rng([r["phases"]["art_start_ms"] for r in rs])} |')


if __name__ == '__main__':
    cmd, path = sys.argv[1], sys.argv[2]
    {'steps': steps, 'cold': cold, 'start': lambda p: start(p, '--phases' in sys.argv)}[cmd](path)
