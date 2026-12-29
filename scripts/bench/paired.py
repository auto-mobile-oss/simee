#!/usr/bin/env python3
"""The rows of docs/benchmarks.md "Shared hosted machines": one benchmark's results from several runners,
compared pair by pair (docs/research/bench-protocol.md "Shared hosted machines").

  paired.py --base ARM RESULT.json...     a Markdown table, and what the text above it must say
  paired.py test                          this script's own test

RESULT.json: a scripts/bench result from each runner, every arm in it measured in turn in the same rounds.
A pair is two arms' values from one round on one runner. The columns: each arm's median over all of its pairs
with the base arm; then, for every other arm, how much the base arm (--base) is above or below it: the mean of
the paired changes (the geometric mean of the ratios, so half and double cancel out) and its 95% interval
(Student's t over the logarithms). "no clear change" when the interval includes zero. A measure where a value is
0 has no ratio: its change is the mean difference, in the measure's own unit, with the interval of the
differences. A row with fewer than MIN_PAIRS pairs or MIN_RUNNERS runners is listed under the table, not in it.

Pairs from one runner are more alike than pairs from two, so the interval is taken twice: over the pairs, and
over the runners (one value each, the mean of its pairs). The row has the lower of the two ends and the higher.

A round where an app rendered no frame has no frame times: Android's 0% janky and 4950 ms are then a placeholder, and
nothing scrolled. Its frame and scroll measures count as having no number.

Rounds where one arm has no number are dropped pairs; failed values and dropped pairs are counted under the table.
"""
import collections
import json
import math
import statistics
import sys
import tempfile

MIN_PAIRS = 18
MIN_RUNNERS = 6
FRAMES = 'frames rendered'
# Student's t, two-sided 95%, by degrees of freedom; past the table the next lower entry, which is wider.
T95 = {1: 12.706, 2: 4.303, 3: 3.182, 4: 2.776, 5: 2.571, 6: 2.447, 7: 2.365, 8: 2.306, 9: 2.262, 10: 2.228,
       11: 2.201, 12: 2.179, 13: 2.160, 14: 2.145, 15: 2.131, 16: 2.120, 17: 2.110, 18: 2.101, 19: 2.093,
       20: 2.086, 22: 2.074, 24: 2.064, 26: 2.056, 28: 2.048, 30: 2.042, 35: 2.030, 40: 2.021, 50: 2.009,
       60: 2.000, 80: 1.990, 100: 1.984, 1000: 1.962}


def t95(df):
    return T95[max(d for d in T95 if d <= df)]


def interval(values):
    """The mean and its 95% interval."""
    mean = statistics.fmean(values)
    if len(values) < 2:
        return mean, -math.inf, math.inf
    half = t95(len(values) - 1) * statistics.stdev(values) / math.sqrt(len(values))
    return mean, mean - half, mean + half


def number(value):
    try:
        v = float(value)
    except (TypeError, ValueError):
        return None
    return v if math.isfinite(v) else None


def frames_of(metric):
    """The prefix of the "frames rendered" count that says whether `metric` was measured at all, if one does."""
    scroll = 'Compose scroll: '
    if metric.startswith(scroll) or 'over the Compose scroll' in metric:
        return [scroll]
    return [''] if metric == FRAMES or metric.startswith(('janky frames', 'frame time')) else []


def load(paths):
    """{measure: {arm: {(runner, round): value or None}}}, in the order the results have them."""
    out = {}
    for path in paths:
        with open(path) as f:
            result = json.load(f)
        still = {(s['arm'], s['round'], s['metric'].removesuffix(FRAMES)) for s in result['samples']
                 if s['metric'].endswith(FRAMES) and number(s['value']) == 0}
        for s in result['samples']:
            if any((s['arm'], s['round'], of) in still for of in frames_of(s['metric'])):
                s['value'] = None
            out.setdefault(s['metric'], {}).setdefault(s['arm'], {})[(path, s['round'])] = number(s['value'])
    return out


def change(pairs):
    """(relative, mean, low, high) of [(runner, base, other)]."""
    relative = all(b > 0 and o > 0 for _, b, o in pairs)
    steps = [(r, math.log(b / o) if relative else b - o) for r, b, o in pairs]
    by_runner = collections.defaultdict(list)
    for r, v in steps:
        by_runner[r].append(v)
    mean, low, high = interval([v for _, v in steps])
    _, rlow, rhigh = interval([statistics.fmean(v) for v in by_runner.values()])
    low, high = min(low, rlow), max(high, rhigh)
    if relative:
        mean, low, high = ((math.exp(v) - 1) * 100 for v in (mean, low, high))
    return relative, mean, low, high


def signed(v, relative):
    text = f'{v:+.0f}' if not relative or abs(v) >= 1 else f'{v:+.1f}'
    if not relative and abs(v) < 10:
        text = f'{v:+.1f}'
    if float(text) == 0 and v:
        text = f'{v:+.1g}'  # a bound just off zero must not read as zero
    return '0' if abs(v) < 1e-9 else text


def cell(pairs):
    relative, mean, low, high = change(pairs)
    unit = '%' if relative else ''
    span = f'({signed(low, relative)} to {signed(high, relative)})'
    if low <= 0 <= high:
        return f'no clear change {span}'
    return f'{signed(mean, relative)}{unit} {span}'


def shown(v):
    return f'{v:,.0f}' if abs(v) >= 100 else f'{v:.3g}'


def table(data, base, order=None):
    arms = order or list(dict.fromkeys(a for by in data.values() for a in by))
    others = [a for a in arms if a != base]
    lines = [f'| Measure | {base} | ' + ' | '.join(others) + ' | ' + ' | '.join(f'{base} against {a} (95% interval)' for a in others) + ' | Pairs |',
             '| --- |' + ' --- |' * (len(arms) + len(others) + 1)]
    notes = []
    for measure, by in data.items():
        row_pairs, dropped = {}, {}
        for a in others:
            if a not in by or base not in by:
                continue
            keys = by[base].keys() | by[a].keys()
            good = [(k[0], by[base][k], by[a][k]) for k in sorted(keys)
                    if by[base].get(k) is not None and by[a].get(k) is not None]
            row_pairs[a], dropped[a] = good, len(keys) - len(good)
        for a in arms:
            failed = sum(v is None for v in by.get(a, {}).values())
            if failed:
                notes.append(f'{measure}: {failed} without a number on {a}')
        notes += [f'{measure}: {n} pair(s) with {a} dropped' for a, n in dropped.items() if n]
        thin = [f'{a}: {len(p)} pairs on {len({r for r, _, _ in p})} runners' for a, p in row_pairs.items()
                if len(p) < MIN_PAIRS or len({r for r, _, _ in p}) < MIN_RUNNERS]
        if thin or not row_pairs:
            notes.append(f'not in the table: {measure} ({"; ".join(thin) or "no pairs"})')
            continue
        medians = {a: shown(statistics.median(v for v in by[a].values() if v is not None)) if a in by else '' for a in arms}
        lines.append(f'| {measure} | {medians[base]} | ' + ' | '.join(medians[a] for a in others) + ' | '
                     + ' | '.join(cell(row_pairs[a]) if a in row_pairs else '' for a in others)
                     + f' | {" / ".join(dict.fromkeys(str(len(p)) for p in row_pairs.values()))} |')
    return lines, notes


def host_lines(paths):
    """What the text above the table must give: the runners, the commit, the date, the load."""
    runners, facts = collections.Counter(), collections.defaultdict(set)
    for path in paths:
        with open(path) as f:
            r = json.load(f)
        rec, run = r.get('record', {}), r.get('runner', {})
        runners[run.get('cpu_model') or rec.get('chip') or 'unknown'] += 1
        for name, v in (('date', (rec.get('date') or '')[:10]), ('commit', rec.get('commit')), ('vCPUs', rec.get('cores')),
                        ('OS', rec.get('os_version')), ('runner image', run.get('runner_image')), ('run', run.get('github_run_url')),
                        ('rounds', rec.get('rounds')), ('command', rec.get('args'))):
            facts[name].add(str(v or ''))
        facts['load at the start'].add(str(rec.get('load1_start')))
    return ['runners: ' + ', '.join(f'{n} {c}' for c, n in runners.most_common())] + [f'{k}: ' + '; '.join(sorted(v)) for k, v in facts.items()]


def test():
    def result(runner, rows):
        return {(runner, i): v for i, v in enumerate(rows)}
    base, other, zero, same = {}, {}, {}, {}
    for r in range(6):
        base.update(result(r, [10 + r, 11 + r, 12 + r]))
        other.update(result(r, [20 + 2 * r, 22 + 2 * r, 24 + 2 * r]))
        zero.update(result(r, [0, 1, 2]))
        same.update(result(r, [10 + r + 1, 11 + r - 1, 12 + r]))
    lines, notes = table({'half': {'a': base, 'b': other}, 'counts': {'a': zero, 'b': other}, 'same': {'a': base, 'b': same}}, 'a')
    assert '| -50% (-50 to -50) | 18 |' in lines[2], lines[2]
    assert '%' not in lines[3], ('a measure with a 0 is a difference', lines[3])
    assert 'no clear change' in lines[4], lines[4]
    assert not notes, notes
    other[(0, 0)] = None
    lines, notes = table({'half': {'a': base, 'b': other}}, 'a')
    assert len(lines) == 2 and any('17 pairs' in n for n in notes) and any('dropped' in n for n in notes), (lines, notes)
    # One runner's three rounds are half, the other fifteen pairs level: the interval over the runners says so.
    lone = {(r, i): (0.5 if r == 0 else 1 + 0.001 * i) for r in range(6) for i in range(3)}
    ones = dict.fromkeys(lone, 1.0)
    lines, _ = table({'lone': {'a': lone, 'b': ones}}, 'a')
    assert 'no clear change' in lines[2], lines[2]
    # A round with no frame has no frame times, and the other measure keeps its own.
    with tempfile.NamedTemporaryFile('w', suffix='.json') as f:
        rows = {'frames rendered': 300, 'frame time p50, ms': 5, 'Compose scroll: frames rendered': 0, 'Compose scroll: janky frames, %': 0,
                'Compose scroll: frame time p50, ms': 4950, 'KVM exits over the Compose scroll, all, per second': 9, 'memory: RSS, MB': 7}
        json.dump({'samples': [{'round': 1, 'arm': 'a', 'metric': m, 'value': v} for m, v in rows.items()]}, f)
        f.flush()
        got = {m: next(iter(by['a'].values())) for m, by in load([f.name]).items()}
    assert got == {m: None if 'Compose' in m else v for m, v in rows.items()}, got
    assert t95(17) == 2.110 and t95(21) == 2.086
    print('all passed')


def main(argv):
    if argv == ['test']:
        return test()
    if len(argv) < 3 or argv[0] != '--base':
        sys.exit(__doc__)
    lines, notes = table(load(argv[2:]), argv[1])
    print('\n'.join(lines + [''] + [f'- {n}' for n in host_lines(argv[2:]) + notes]))


if __name__ == '__main__':
    main(sys.argv[1:])
