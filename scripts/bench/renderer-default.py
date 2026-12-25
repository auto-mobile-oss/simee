#!/usr/bin/env python3
"""renderer-default.sh's verdict: does simee's gfxstream build hold up against Google's prebuilt?

    python3 -I scripts/bench/renderer-default.py RESULT.json...   # *.host.json are skipped

Each RESULT is one of renderers.sh --deep's. The fork holds up when, on every API of the issue (30, 33, 36),
quiet and under load, no measure is worse than Google's by more than its allowance (RULES: a share
of Google's median or an absolute step, whichever is larger; the step is what a user can't notice
or the script can't resolve), and no correctness check fails that Google's passes. Per measure:

  ok      the fork's median is within the allowance
  WORSE   it is past the allowance and every fork round is worse than every Google round
  unsure  it is past the allowance but the rounds overlap; or an arm's rounds scatter (IQR) by more
          than the allowance and the fork's median isn't better; or an arm has under 3 numbers
  LOOK    a screen differs from Google's by more than Google's own rounds do: open the shots

PASS (exit 0): all ok. FAIL (1): any WORSE, or a check or boot that failed only on the fork.
INCONCLUSIVE (5): anything else, a missing API or a quiet result that didn't pass the gate. What
failed on both arms is reported and doesn't count against the fork.
"""
import json, re, statistics, sys

GOOGLE, FORK = 'Google prebuilt', 'simee fork'
APIS = ('30', '33', '36')
# (measure, share of Google's median, absolute step). First match wins; no match: reported only.
RULES = [
    (r'renderer init, .*, s', 0.10, 0.1),
    (r'launcher has focus, s', 0.05, 1.0),  # polled each second
    (r'boot: launch until sys.boot_completed, s', 0.05, 0.5),
    (r'^guest reboot: until', 0.10, 1.0),
    (r'cold app launch', 0.10, 15),
    (r'^under load: .*janky', 0.10, 5),
    (r'janky frames, %', 0.10, 2),
    (r'frame time p90, ms', 0.10, 2),
    (r'idle host CPU', 0.10, 0.5),
    (r'^swipes: host CPU', 0.10, 3),
    (r'(RSS|footprint).*MB', 0.05, 20),
]
LOOK_STEP = 2.0  # points of differing pixels over Google's own largest
BLANK_STEP = 0.05  # share of the dominant color over Google's own largest


def numbers(values):
    return [v for v in values if isinstance(v, (int, float))]


def iqr(values):
    q = statistics.quantiles(values, n=4, method='inclusive')
    return q[2] - q[0]


def judge(metric, g, f):
    """('ok'|'WORSE'|'FAILED'|'unsure'|'LOOK'|'both'|None, why) for one measure's rounds (None: not judged)."""
    gn, fn = numbers(g), numbers(f)
    # A boot that crashed or never finished is a result; any other word is a reading that wasn't made.
    g_words, f_words = ([v for v in vs if v in ('crashed', 'never')] for vs in (g, f))
    if metric.endswith('(1 = yes)'):
        if len(fn) < len(f) or not fn:
            return 'unsure', 'the check did not run'
        if min(fn) == 1:
            return 'ok', ''
        if gn and max(gn) == 0:
            return 'both', 'fails on both'
        return ('FAILED', 'fails on the fork only') if gn and min(gn) == 1 else ('unsure', 'fails on both, not always')
    if 'share of the dominant' in metric or 'pixels differing' in metric:
        if not fn or not gn:
            return 'unsure', 'no capture'
        look = 'pixels differing' in metric
        if max(fn) <= max(gn) + (LOOK_STEP if look else BLANK_STEP):
            return 'ok', ''
        return ('LOOK', 'the picture differs') if look else ('FAILED', 'a flat, blank screen')
    rule = next(((rel, step) for pat, rel, step in RULES if re.search(pat, metric)), None)
    if rule is None:
        return None, ''
    if len(f_words) > len(g_words):
        return 'FAILED', f'{", ".join(map(str, f_words))} on the fork'
    if len(gn) < 3 or len(fn) < 3:
        return 'unsure', 'under 3 numbers'
    gm, fm = statistics.median(gn), statistics.median(fn)
    allowance = max(rule[0] * gm, rule[1])
    if fm > gm + allowance:
        return ('WORSE', 'no overlap') if min(fn) > max(gn) else ('unsure', 'past the allowance, rounds overlap')
    if fm > gm and max(iqr(gn), iqr(fn)) > allowance:
        return 'unsure', 'the rounds scatter by more than the allowance'
    return 'ok', ''


def series(result):
    """{metric: {arm: [values in round order]}}, in the order first recorded."""
    out = {}
    for s in result['samples']:
        out.setdefault(s['metric'], {}).setdefault(s['arm'], []).append(s['value'])
    return out


def verdict(results):
    """(PASS|FAIL|INCONCLUSIVE, lines) over the loaded results."""
    lines, bad, open_, seen = [], [], [], set()
    for r in results:
        name, rec = r['benchmark'], r['record']
        m = re.fullmatch(r'renderers-api(\d+)(-loaded)?', name)
        if m:
            seen.add((m[1], bool(m[2])))
        # A loaded result is never publishable by design; noise is judged per measure, and keeps a row
        # out of docs/benchmarks.md, not out of this decision.
        why = [w for w in rec['not_publishable'] if not w.startswith(('noisy: ', 'no number: '))]
        if why and rec.get('load') is None:
            open_.append(f'{name}: {"; ".join(why)}')
        lines += ['', f'{name} ({rec["rounds"]} rounds, simee {rec.get("commit")})']
        for metric, arms in series(r).items():
            g, f = arms.get(GOOGLE, []), arms.get(FORK, [])
            state, note = judge(metric, g, f)
            if state is None:
                continue
            med = [f'{statistics.median(numbers(v)):g}' if numbers(v) else 'none' for v in (g, f)]
            lines.append(f'  {state:7} {metric}: Google {med[0]}, fork {med[1]}' + (f' ({note})' if note else ''))
            if state in ('WORSE', 'FAILED'):
                bad.append(f'{name}: {metric}')
            elif state in ('unsure', 'LOOK'):
                open_.append(f'{name}: {metric} ({note})')
    for api in APIS:
        for loaded in (False, True):
            if (api, loaded) not in seen:
                open_.append(f'API {api}{" under load" if loaded else ""}: not measured')
    word = 'FAIL' if bad else 'INCONCLUSIVE' if open_ else 'PASS'
    lines += ['', {'PASS': 'PASS: the fork can become the macOS default, with Google\'s prebuilt as the fallback.',
                   'FAIL': 'FAIL: keep Google\'s prebuilt as the macOS default.',
                   'INCONCLUSIVE': 'INCONCLUSIVE: keep Google\'s prebuilt until these are settled.'}[word]]
    lines += [f'  worse on the fork: {b}' for b in bad] + [f'  open: {o}' for o in open_]
    return word, lines


def main():
    paths = [p for p in sys.argv[1:] if not p.endswith('.host.json')]
    if not paths or sys.argv[1] in ('-h', '--help'):
        print(__doc__.strip())
        return 0 if len(sys.argv) > 1 and sys.argv[1] in ('-h', '--help') else 2
    results = []
    for p in paths:
        with open(p) as f:
            results.append(json.load(f))
    print(results[0].get('note', ''))
    word, lines = verdict(results)
    print('\n'.join(lines))
    return {'PASS': 0, 'FAIL': 1, 'INCONCLUSIVE': 5}[word]


if __name__ == '__main__':
    sys.exit(main())
