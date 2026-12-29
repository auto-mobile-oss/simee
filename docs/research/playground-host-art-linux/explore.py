"""Explores the Playground on host ART with `host_app` only (simee's `explore` method wants a device).

    python3 -I explore.py --simee target/release/simee --apk playground.apk --sdk SDKDIR --out OUT [--max-runs 120]

Each `host_app` run is a new process, so a screen is reached by replaying the steps that led to it. Per run: replay a
screen's path, then try up to --batch untried elements of it (`tap X,Y`, `observe`, `back`, `observe`), and stop the
run early when `back` didn't return to the screen. A new screen (its texts and activity) is queued with its path.
A swipe up on a scrollable screen is tried as one more element. Writes OUT/explore.json.
"""
import argparse
import hashlib
import json
import os
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hostlib as h  # noqa: E402


def sig(activity, texts):
    key = activity + '\n' + '\n'.join(sorted(set(texts)))
    return hashlib.sha1(key.encode()).hexdigest()[:10]


def candidates(elements):
    """Elements to try on a screen: [(name, step)] for clickable ones, text fields, scrollables."""
    out, seen = [], set()
    labels = [(e['bounds'], e['label']) for e in elements if e.get('label')]
    for e in elements:
        b = e['bounds']
        cx, cy = b['x'] + b['width'] // 2, b['y'] + b['height'] // 2
        if b['width'] >= 1080 and b['height'] >= 2000:
            continue
        acts = e.get('actions') or []
        if 'click' in acts or e['role'] in ('textfield', 'edit', 'input', 'switch', 'checkbox', 'slider'):
            inside = [t for (bb, t) in labels if bb['x'] >= b['x'] - 2 and bb['y'] >= b['y'] - 2
                      and bb['x'] + bb['width'] <= b['x'] + b['width'] + 2 and bb['y'] + bb['height'] <= b['y'] + b['height'] + 2]
            name = (' / '.join(dict.fromkeys(inside)) or e['role'])[:60].replace('\n', ' ')
            key = (name, cx // 20, cy // 20)
            if key in seen or cy < 0 or cy > 2400:
                continue
            seen.add(key)
            out.append((f'{name} @{cx},{cy}', f'tap {cx},{cy}', e['role']))
    for e in elements:
        if 'scroll' in (e.get('actions') or []):
            b = e['bounds']
            if b['height'] >= 400:
                x = b['x'] + b['width'] // 2
                out.append((f'swipe-up in {b["width"]}x{b["height"]}@{b["x"]},{b["y"]}', f'swipe {x},{b["y"] + b["height"] * 4 // 5} {x},{b["y"] + b["height"] // 5} 300', 'scroll'))
                break
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--simee', required=True)
    ap.add_argument('--apk', required=True)
    ap.add_argument('--sdk', required=True)
    ap.add_argument('--out', required=True)
    ap.add_argument('--max-runs', type=int, default=120)
    ap.add_argument('--max-depth', type=int, default=5)
    ap.add_argument('--batch', type=int, default=5)
    a = ap.parse_args()
    os.makedirs(a.out, exist_ok=True)
    server = h.Server(os.path.abspath(a.simee), os.path.join(a.out, 'serve'), h.env_for(a.sdk))
    screens, edges, failures, runs, stood, notes = {}, [], [], [], {}, []
    seen_shots = os.path.join(a.out, 'shots')
    os.makedirs(seen_shots, exist_ok=True)

    def call(steps):
        r, spans, m = server.call('host_app', {'apk': a.apk, 'sandbox': False, 'steps': steps, 'timeout_s': 180}, measure=False)
        runs.append({'steps': len(steps), 'wall_s': round(m['wall_s'], 3), 'status': r.get('status'), 'start_ms': r.get('start_ms'),
                     'duration_ms': r.get('duration_ms'), 'ok': r.get('ok'), 'error': r.get('error')})
        for s in r.get('stood_in', []) + [x for st in r.get('steps', []) for x in st.get('stood_in', [])]:
            stood[(s['kind'], s['name'])] = s.get('harmless') or 'UNREVIEWED'
        return r

    def register(path, step_result):
        s = sig(step_result.get('activity', ''), step_result.get('texts', []))
        if s not in screens:
            screens[s] = {'sig': s, 'path': path, 'activity': step_result.get('activity'), 'texts': step_result.get('texts', []),
                          'depth': len(path), 'candidates': None, 'tried': set(), 'elements': 0}
            print(f'new screen {s} depth {len(path)} via {path[-1:]}: {" | ".join(step_result.get("texts", []))[:90]}', flush=True)
        return s

    r = call(['observe'])
    first = register([], r['steps'][0])
    screens[first]['elements_raw'] = r['steps'][0]['elements']
    queue = [first]
    t0 = time.time()
    while queue and len(runs) < a.max_runs:
        cur = screens[queue.pop(0)]
        if cur['candidates'] is None:
            if 'elements_raw' not in cur:
                r = call(cur['path'] + ['observe'])
                if not r.get('steps') or not r['steps'][-1]['ok']:
                    failures.append({'path': cur['path'], 'what': 'replay failed', 'error': r.get('error')})
                    continue
                cur['elements_raw'] = r['steps'][-1]['elements']
            cur['candidates'] = candidates(cur['elements_raw'])
            cur['elements'] = len(cur['elements_raw'])
        while len(runs) < a.max_runs:
            todo = [c for c in cur['candidates'] if c[0] not in cur['tried']]
            if not todo:
                break
            batch = todo[:a.batch]
            steps = list(cur['path'])
            marks = []
            for name, step, role in batch:
                marks.append((name, step, len(steps)))
                steps += [step, 'observe']
                if step.startswith('swipe'):
                    steps += ['swipe 540,600 540,1800 300', 'observe']
                else:
                    steps += ['back', 'observe']
                if 'textfield' == role or role in ('edit', 'input'):
                    steps.insert(len(steps) - 2, 'text hello')
            if len(cur['path']) == 0 and not cur.get('held'):
                cur['held'] = True
                c = batch[0]
                steps += [c[1].replace('tap', 'hold', 1), 'observe']
            if cur['depth'] == 0 and not cur.get('shot'):
                cur['shot'] = True
                steps += [f'screenshot {os.path.abspath(seen_shots)}/{cur["sig"]}.png']
            r = call(steps)
            got = r.get('steps', [])
            base = len(cur['path'])
            for name, step, at in marks:
                cur['tried'].add(name)
                if at + 2 > len(got):
                    failures.append({'path': cur['path'], 'step': step, 'name': name, 'what': 'run ended before it', 'error': r.get('error'), 'status': r.get('status')})
                    break
                res, obs = got[at], got[at + 1]
                if not res['ok']:
                    failures.append({'path': cur['path'], 'step': step, 'name': name, 'what': 'step failed', 'result': {k: v for k, v in res.items() if k != 'elements'}})
                    break
                new = register(cur['path'] + [step], obs)
                edges.append({'from': cur['sig'], 'step': step, 'name': name, 'to': new, 'home': obs.get('home')})
                if new != cur['sig'] and 'elements_raw' not in screens[new] and 'elements' in obs:
                    screens[new]['elements_raw'] = obs['elements']
                    screens[new]['first_seen_ms'] = obs.get('ms')
                if new != cur['sig'] and new not in queue and not screens[new].get('queued') and screens[new]['depth'] <= a.max_depth:
                    screens[new]['queued'] = True
                    queue.append(new)
                if at + 4 > len(got):
                    break
                back = got[at + 3]
                back_to = sig(back.get('activity', ''), back.get('texts', []))
                if back.get('home'):
                    notes.append({'path': cur['path'], 'step': step, 'name': name, 'what': 'back leaves the app (home)'})
                    break
                if back_to != cur['sig'] and not step.startswith('swipe'):
                    failures.append({'path': cur['path'], 'step': step, 'what': 'back did not return to the screen', 'name': name, 'ended_on': back_to})
                    break
            if r.get('status') != 'done':
                failures.append({'path': cur['path'], 'what': 'run status ' + str(r.get('status')), 'error': r.get('error')})
        print(f'done {cur["sig"]}; runs {len(runs)}, screens {len(screens)}, queue {len(queue)}, {time.time() - t0:.0f}s', flush=True)
    server.stop()
    for s in screens.values():
        s['tried'] = sorted(s['tried'])
        s.pop('elements_raw', None)
        s['candidates'] = [c[0] for c in s['candidates'] or []]
    out = {'machine': h.machine(), 'screens': list(screens.values()), 'edges': edges, 'failures': failures, 'notes': notes, 'runs': runs,
           'stood_in': [{'kind': k[0], 'name': k[1], 'harmless': v} for k, v in sorted(stood.items())], 'queue_left': len(queue)}
    json.dump(out, open(os.path.join(a.out, 'explore.json'), 'w'), indent=1)
    print(f'{len(screens)} screens, {len(runs)} runs, {len(failures)} failures, {len(stood)} stood_in')


main()
