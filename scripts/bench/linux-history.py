#!/usr/bin/env python3
"""History and regression check for the Linux KVM benchmark (.github/workflows/bench-linux.yml).

  linux-history.py record RESULT.json --run URL --sha SHA [--date ISO]
      one history line (JSON) for a scripts/bench/linux-kvm.sh result: when, which run and commit,
      the runner's CPU model, the rounds, the median of every measure per arm, the measures that
      were over their noise budget, and summarize.py check's verdict (`publishable`,
      `not_publishable`). A run that may not enter the history prints why on stderr and exits 4,
      with nothing on stdout: summarize.py check's reasons decide it, except the two a hosted
      runner always has (the quiet gate is off, and noisy measures, which are skipped one by one),
      with the runner's load before measuring held to MAX_LOAD_PER_CPU in the gate's place. A
      noisy measure of the stock emulator goes in `control_noisy`, apart from simee's (`noisy`),
      which it must not keep from being compared.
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
      record is added to HISTORY with its `regressions` (empty when clean) and `noisy_streak` (how
      many runs in a row each measure was skipped as noisy), which the baseline and the next
      comparison read. A measure skipped NOISE_ALERT_RUNS runs in a row (and again at every
      multiple) is named in the report: "measure X has been too noisy to compare for N runs".

Records from before 2026-12-26 also have arms named `stock arm: emu` and `stock arm: SDK emulator`,
from a second benchmark in the same job (android-boot.sh: emu on its QEMU board against the stock
emulator, 3 rounds, boots only). Those series ended when the stock emulator joined linux-kvm.sh's own
rounds as `SDK emulator`: another script measured them, so no new number continues them.

Every measure of this benchmark is lower-is-better except the counts in COUNTS and the rates in
MiB/s, which are never compared. A measure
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

COUNTS = ('frames rendered', 'Compose scroll: frames rendered')
# The pinned SDK emulator is a control, not simee: its medians are recorded and shown beside a
# regression (the same runner slowing both arms points at the runner), never reported as one.
CONTROL_ARMS = ('SDK emulator',)
# summarize.py check's reasons a hosted runner always gives. The gate is replaced by the load limit
# below; a noisy measure is left out of the comparison on its own instead of discarding the run.
EXEMPT_REASONS = ('the quiet gate did not run', 'noisy: ')
MIN_ROUNDS = 3  # the protocol's floor for a median (docs/research/bench-protocol.md)
# The 1-minute load per CPU the run may start with. quiet.sh's 0.5 is for a host with nothing else
# on it; a hosted runner after the settle step reads about 0.5 per CPU (the reference run: 1.9 to
# 2.2 on 4 CPUs), so 0.5 would reject many nights. One runnable task per CPU is a saturated
# runner: that's what this excludes, with margin over the normal reading.
MAX_LOAD_PER_CPU = 1.0
NOISE_ALERT_RUNS = 5  # runs in a row a measure may be skipped as noisy before the report says so
REPORT_CHANGE = 0.10  # a persisting regression is re-reported when a value moves this much
MIN_STEP = 0.5  # units: a change smaller than this is never a regression (0.1 s, 0.3 ms, 0 % janky)


def _noisy(rec, control):
    """The noisy measures of simee's arms, or of the control arms (`control`). summarize.py's entries
    read "<measure> (<arm>) IQR/p50 ..."."""
    return [n.split(' (')[0] for n in rec.get('noisy', [])
            if any(f' ({a}) ' in n for a in CONTROL_ARMS) == control]


def record(result_path, run, sha, date=None):
    with open(result_path) as f:
        r = json.load(f)
    runner = r.get('runner', {})
    rec = r.get('record', {})
    return {
        'load1_start': rec.get('load1_start'),
        'cpus': rec.get('cores'),
        'date': date or datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ'),
        'run': run,
        'sha': sha,
        'cpu_model': runner.get('cpu_model') or 'unknown',
        'rounds': rec.get('rounds', 0),
        'medians': dict(r.get('medians', {})),
        'noisy': _noisy(rec, False),
        'control_noisy': _noisy(rec, True),
        'publishable': bool(rec.get('publishable')),
        'not_publishable': list(rec.get('not_publishable', [])),
    }


def disallowed(reasons, rounds):
    """summarize.py check's reasons that keep a run out, or None: every reason but EXEMPT_REASONS."""
    left = [x for x in reasons if not x.startswith(EXEMPT_REASONS)]
    if (rounds or 0) < MIN_ROUNDS and not any('round' in x for x in left):
        left.append(f"{rounds or 0} round(s); at least {MIN_ROUNDS} are needed")
    return '; '.join(left) or None


def ineligible(rec):
    """Why `rec` may not enter the history or serve as a baseline, or None. The runner can't pass
    quiet.sh's gate (a hosted VM is never idle, so the workflow passes --no-quiet-gate); the load
    the run recorded before measuring, after the workflow let it settle, is held to the gate's
    limit instead. A record with no load is not trusted."""
    if (rec.get('rounds') or 0) < MIN_ROUNDS:
        return f"{rec.get('rounds') or 0} round(s); at least {MIN_ROUNDS} are needed"
    # Records written before the verdict was recorded have no `not_publishable`: rounds and load
    # are all that can be checked for them.
    why = disallowed(rec.get('not_publishable', []), rec.get('rounds'))
    if why:
        return f'summarize.py check: {why}'
    return load_problem(rec.get('load1_start'), rec.get('cpus'))


def load_problem(load, cpus):
    """Why a run that started at 1-minute load `load` on `cpus` CPUs is not trusted, or None."""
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


def was_noisy(rec, arm, metric):
    return metric in (rec.get('control_noisy' if arm in CONTROL_ARMS else 'noisy') or [])


def noise_streaks(history, new):
    """How many runs in a row (this one included) each measure skipped by `new` was skipped."""
    before = history[-1].get('noisy_streak', {}) if history else {}
    return {k: before.get(k, 0) + 1 for k in sorted(set(new.get('noisy') or []))}


def noise_alerts(streaks, every=NOISE_ALERT_RUNS):
    return [f'measure {k} has been too noisy to compare for {n} runs'
            for k, n in streaks.items() if n >= every and n % every == 0]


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
    regressions, controls = [], []
    for arm, medians in new['medians'].items():
        for metric, value in medians.items():
            noisy = was_noisy(new, arm, metric)
            if metric in COUNTS or metric.endswith('MiB/s') or noisy or not isinstance(value, (int, float)):
                continue
            before = [h['medians'][arm][metric] for h in prior
                      if isinstance(h.get('medians', {}).get(arm, {}).get(metric), (int, float))
                      and not was_noisy(h, arm, metric)]
            if len(before) < min_prior:
                continue
            base = statistics.median(before)
            step = value - base
            if arm in CONTROL_ARMS:
                if 'sys.boot_completed' in metric and base:
                    controls.append(f"control: the pinned SDK emulator's {metric} was {value:g} against a "
                                    f"baseline of {base:g} ({step / base * 100:+.0f}%) on this runner")
                continue
            if step >= MIN_STEP and step > base * tolerance_for(metric, tolerance):
                regressions.append({'arm': arm, 'metric': metric, 'baseline': base, 'value': value,
                                    'change': step / base if base else None, 'prior': len(before)})
    return regressions, [f"baseline: median of the last {len(prior)} run(s) on {new['cpu_model']}"] + controls


def changed(before, now):
    """Whether `now` (key to value) differs from `before` by a key, or by REPORT_CHANGE in a value."""
    if set(before) != set(now):
        return True
    return any(abs(now[k] - before[k]) > REPORT_CHANGE * abs(before[k]) for k in now if before[k])


def regressions_of(regs):
    return {f"{r['arm']}: {r['metric']}": r['value'] for r in regs}


def report(regressions, notes, new, alerts=()):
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
    if alerts:
        lines += [''] + [f'Noise alert: {a}.' for a in alerts]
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
    streaks = noise_streaks(history, new)
    print(report(regs, notes, new, noise_alerts(streaks)))
    if a.append:
        new['regressions'] = now
        new['noisy_streak'] = streaks
        with open(a.history, 'a') as f:
            f.write(json.dumps(new, sort_keys=True) + '\n')
    if not regs:
        return 0
    return 3 if changed(before, now) else 5


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
