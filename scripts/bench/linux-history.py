#!/usr/bin/env python3
"""History and regression check for the Linux KVM benchmark (.github/workflows/bench-linux.yml).

  linux-history.py record RESULT.json --run URL --sha SHA [--date ISO]
      one history line (JSON) for a scripts/bench/linux-kvm.sh result: when, which run and commit,
      the runner's CPU model, the rounds, the median of every measure per arm, and the measures
      that were over their noise budget. A run that may not enter the history (fewer than
      MIN_ROUNDS rounds, or a runner that was not quiet when measuring began) prints why on stderr
      and exits 4, with nothing on stdout.
  linux-history.py compare HISTORY.jsonl RECORD.json [--append] [--window N] [--min-prior N]
                           [--tolerance F]
      compares the record with the median of the last N earlier records on the same CPU model
      (GitHub's pool mixes CPU generations, so another model is not a baseline). A measure
      regresses when it is worse than that median by more than max(tolerance, 2 x its noise budget)
      and by at least its minimum absolute step. The baseline is frozen while a regression lasts:
      records that regressed are never part of it, so a regression that persists can't pull the
      median up to itself and read as recovered. Prints a Markdown report. Exit status: 0 for no
      regression (or too little history to compare, which the report says), 3 for a regression that
      is new or whose numbers moved by REPORT_CHANGE or more since the previous record, 5 for a
      regression that is the same as the previous record's (nothing new to say). With --append the
      record is added to HISTORY with its `regressions` (empty when clean), which the baseline and
      the next comparison read.

Every measure of this benchmark is lower-is-better except the count it lists in COUNTS. A measure
that was over its noise budget in the new run is not compared: its median isn't one to act on (a
failed sample is already left out of a median by summarize.py). docs/research/linux-kvm-bench.md
"History and regressions".
"""
import argparse
import datetime
import json
import os
import statistics
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import summarize  # noqa: E402

COUNTS = ('frames rendered',)
MIN_ROUNDS = 3  # the protocol's floor for a median (docs/research/bench-protocol.md)
# The 1-minute load per CPU the run may start with. quiet.sh's 0.5 is for a host with nothing else
# on it; a hosted runner after the settle step reads about 0.5 per CPU (the reference run: 1.9 to
# 2.2 on 4 CPUs), so 0.5 would reject many nights. One runnable task per CPU is a saturated
# runner: that's what this excludes, with margin over the normal reading.
MAX_LOAD_PER_CPU = 1.0
REPORT_CHANGE = 0.10  # a persisting regression is re-reported when a value moves this much
MIN_STEP = 0.5  # units: a change smaller than this is never a regression (0.1 s, 0.3 ms, 0 % janky)


def record(result_path, run, sha, date=None):
    with open(result_path) as f:
        r = json.load(f)
    runner = r.get('runner', {})
    noisy = [n.split(' (')[0] for n in r.get('record', {}).get('noisy', [])]
    rec = r.get('record', {})
    return {
        'load1_start': rec.get('load1_start'),
        'cpus': rec.get('cores'),
        'date': date or datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ'),
        'run': run,
        'sha': sha,
        'cpu_model': runner.get('cpu_model') or 'unknown',
        'rounds': r.get('record', {}).get('rounds', 0),
        'medians': r.get('medians', {}),
        'noisy': noisy,
    }


def ineligible(rec):
    """Why `rec` may not enter the history or serve as a baseline, or None. The runner can't pass
    quiet.sh's gate (a hosted VM is never idle, so the workflow passes --no-quiet-gate); the load
    the run recorded before measuring, after the workflow let it settle, is held to the gate's
    limit instead. A record with no load is not trusted."""
    if (rec.get('rounds') or 0) < MIN_ROUNDS:
        return f"{rec.get('rounds') or 0} round(s); at least {MIN_ROUNDS} are needed"
    load, cpus = rec.get('load1_start'), rec.get('cpus')
    if not isinstance(load, (int, float)) or not cpus:
        return 'no load or CPU count recorded before measuring'
    if load >= MAX_LOAD_PER_CPU * cpus:
        return f'1-minute load {load} at the start, not below {MAX_LOAD_PER_CPU * cpus:g} ({MAX_LOAD_PER_CPU:g} x {cpus} CPUs)'
    return None


def load_history(path):
    out = []
    try:
        with open(path) as f:
            for line in f:
                line = line.strip()
                if line:
                    out.append(json.loads(line))
    except FileNotFoundError:
        pass
    return out


def tolerance_for(metric, floor):
    budget = summarize.noise_budget(metric)
    return max(floor, 2 * budget) if budget else floor


def compare(history, new, window=5, min_prior=3, tolerance=0.20):
    """(regressions, notes): regressions are dicts of arm, metric, baseline, value, change."""
    prior = [h for h in history if h.get('cpu_model') == new['cpu_model'] and h.get('run') != new['run']
             and not ineligible(h) and not h.get('regressions')]
    prior = prior[-window:]
    if len(prior) < min_prior:
        return [], [f"{len(prior)} earlier run(s) on {new['cpu_model']}; {min_prior} are needed for a baseline"]
    regressions = []
    for arm, medians in new['medians'].items():
        for metric, value in medians.items():
            if metric in COUNTS or metric in new['noisy'] or not isinstance(value, (int, float)):
                continue
            before = [h['medians'][arm][metric] for h in prior
                      if isinstance(h.get('medians', {}).get(arm, {}).get(metric), (int, float))
                      and metric not in h.get('noisy', [])]
            if len(before) < min_prior:
                continue
            base = statistics.median(before)
            step = value - base
            if step >= MIN_STEP and step > base * tolerance_for(metric, tolerance):
                regressions.append({'arm': arm, 'metric': metric, 'baseline': base, 'value': value,
                                    'change': step / base if base else None, 'prior': len(before)})
    return regressions, [f"baseline: median of the last {len(prior)} run(s) on {new['cpu_model']}"]


def changed(before, now):
    """Whether `now` (key to value) differs from `before` by a key, or by REPORT_CHANGE in a value."""
    if set(before) != set(now):
        return True
    return any(abs(now[k] - before[k]) > REPORT_CHANGE * abs(before[k]) for k in now if before[k])


def regressions_of(regs):
    return {f"{r['arm']}: {r['metric']}": r['value'] for r in regs}


def report(regressions, notes, new):
    lines = [f"Linux KVM benchmark, {new['date']}, commit {new['sha'][:12]}, [run]({new['run']}), "
             f"{new['rounds']} rounds, runner CPU {new['cpu_model']}.", ''] + notes + ['']
    if regressions:
        lines += ['| Arm | Measure | Baseline | This run | Change |', '| --- | --- | --- | --- | --- |']
        for r in regressions:
            ch = f"+{r['change'] * 100:.0f}%" if r['change'] is not None else 'new'
            lines.append(f"| {r['arm']} | {r['metric']} | {r['baseline']:.2f} | {r['value']:.2f} | {ch} |")
    elif any('are needed' in n for n in notes):
        lines.append('Not compared.')
    else:
        lines.append('No measure is worse than its baseline by more than its tolerance.')
    return '\n'.join(lines)


def main(argv):
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    sub = p.add_subparsers(dest='cmd', required=True)
    rec = sub.add_parser('record')
    rec.add_argument('result')
    rec.add_argument('--run', required=True)
    rec.add_argument('--sha', required=True)
    rec.add_argument('--date')
    cmp_ = sub.add_parser('compare')
    cmp_.add_argument('history')
    cmp_.add_argument('record')
    cmp_.add_argument('--append', action='store_true')
    cmp_.add_argument('--window', type=int, default=5)
    cmp_.add_argument('--min-prior', type=int, default=3)
    cmp_.add_argument('--tolerance', type=float, default=0.20)
    a = p.parse_args(argv)
    if a.cmd == 'record':
        rec = record(a.result, a.run, a.sha, a.date)
        why = ineligible(rec)
        if why:
            print(f'not entered in the history: {why}', file=sys.stderr)
            return 4
        print(json.dumps(rec, sort_keys=True))
        return 0
    with open(a.record) as f:
        new = json.loads(f.readline())
    history = load_history(a.history)
    regs, notes = compare(history, new, a.window, a.min_prior, a.tolerance)
    now = regressions_of(regs)
    before = history[-1].get('regressions', {}) if history else {}
    print(report(regs, notes, new))
    if a.append:
        new['regressions'] = now
        with open(a.history, 'a') as f:
            f.write(json.dumps(new, sort_keys=True) + '\n')
    if not regs:
        return 0
    return 3 if changed(before, now) else 5


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
