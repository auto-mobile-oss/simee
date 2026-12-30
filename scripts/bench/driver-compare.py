#!/usr/bin/env python3
"""What scripts/bench/driver-compare.sh needs worked out: its arms' names, and its results compared.

  driver-compare.py arms SPEC SPEC...       one line per arm, tab-separated: label, renderer, driver, lavapipe release, mode
  driver-compare.py report RESULT.json...   Markdown: every arm against the first, round by round, for each CPU model

SPEC is RENDERER+DRIVER or RENDERER+DRIVER+MODE. RENDERER: `pinned` (the release simee pins), a release of auto-mobile-oss/gfxstream
(`simee-2026.12.29`) or `google` (the SDK's). DRIVER: `swiftshader`, `lavapipe` (the one simee pins; with `google`,
Google's own) or a release of auto-mobile-oss/mesa (`lavapipe-26.2.8-12`). MODE: `dmabuf` (the driver's memory reaches
the guest as dma-bufs, not opaque file descriptors), `x11` (emu has an X display) or `software` (no KVM). Labels start with a letter, so that one
spec given twice makes two arms: a comparison that should find nothing.

A pair is one round on one runner. The change and its interval are paired.py's: the mean of the paired changes, with
the wider of the intervals over the pairs and over the runners. Two runners' numbers are never compared with each other.
With one runner there is no interval over runners, and the table says so. A round in which Android logged a crash on
either arm is marked, and the change without those rounds is given beside the change with them.
"""
import collections
import json
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import paired  # noqa: E402

CRASHES = 'guest crashes logged'
PROBLEMS = 'problems'
COUNTS = (CRASHES, PROBLEMS)
RENDERER = re.compile(r'pinned|google|simee-\d{4}\.\d{2}\.\d{2}(?:\.\d+)?')
LAVAPIPE = re.compile(r'lavapipe-\d+\.\d+\.\d+-\d+')
MODES = ('dmabuf', 'x11', 'software')
MIN_PAIRS = 3


def arm(index, spec):
    """(label, renderer, driver, lavapipe release or '-', mode or '-') of a spec."""
    renderer, plus, driver = spec.partition('+')
    driver, moded, mode = driver.partition('+')
    if moded and mode not in MODES:
        raise ValueError(f'{spec}: expected the mode {", ".join(MODES)}')
    if not plus or not RENDERER.fullmatch(renderer):
        raise ValueError(f'{spec}: expected RENDERER+DRIVER, with the renderer pinned, google or simee-YYYY.MM.DD[.N]')
    release = '-'
    if LAVAPIPE.fullmatch(driver):
        if renderer == 'google':
            raise ValueError(f"{spec}: Google's renderer runs with its own drivers: google+lavapipe or google+swiftshader")
        driver, release = 'lavapipe', driver
    elif driver not in ('swiftshader', 'lavapipe'):
        raise ValueError(f'{spec}: expected the driver swiftshader, lavapipe or lavapipe-VERSION-N')
    return f'{chr(ord("A") + index)}:{spec}', renderer, driver, release, mode or '-'


def arms(specs):
    if not 2 <= len(specs) <= 6:
        raise ValueError('expected 2 to 6 arms')
    return [arm(i, s) for i, s in enumerate(specs)]


def cell(pairs):
    """paired.py's words for [(runner, round, first arm, other arm)]: how far the other is above the first."""
    if len(pairs) < MIN_PAIRS:
        return f'too few pairs ({len(pairs)})', False
    runners = {r for r, *_ in pairs}
    # paired.py takes an interval over the runners too, which one runner doesn't have: over its rounds alone then.
    given = [((r, n) if len(runners) == 1 else r, other, first) for r, n, first, other in pairs]
    text = paired.cell(given)
    return text, not text.startswith('no clear change')


def tables(results):
    """The report's lines for [(path, result)]."""
    data = paired.load([p for p, _ in results])
    labels = list(dict.fromkeys(s['arm'] for _, r in results for s in r['samples']))
    labels.sort()
    first, others = labels[0], labels[1:]
    cpus = collections.defaultdict(set)
    for path, r in results:
        cpus[(r.get('host_start') or {}).get('cpu') or 'unknown CPU'].add(path)
    groups = list(cpus.items())
    if len(groups) > 1:
        groups.append(('All runners', {p for p, _ in results}))
    marked = {a: {k for k, v in data.get(CRASHES, {}).get(a, {}).items() if v} for a in labels}
    lines, clear, compared = [], 0, 0
    for name, paths in groups:
        whole = name == 'All runners'
        lines += ['', f'### {name} ({len(paths)} runner{"s" if len(paths) > 1 else ""})', '']
        if len(paths) == 1:
            lines += ['One runner: the intervals are over its rounds alone, and another runner may differ by more.', '']
        elif len(paths) == 2:
            lines += ['Two runners: two values say little about how runners differ, so the intervals are wide.', '']
        with_marks = any(k[0] in paths for a in labels for k in marked[a])
        head = [f'{o} against {first} (95% interval)' + extra for o in others for extra in (['', ', rounds without a crash'] if with_marks else [''])]
        lines += ['| ' + ' | '.join(['Measure', *(f'{a} (median)' for a in labels), *head, 'Pairs']) + ' |', '| --- |' + ' --- |' * (len(labels) + len(head) + 1)]
        for measure, by in data.items():
            if measure in COUNTS:
                continue
            row, counts = [], []
            for a in labels:
                values = [v for k, v in by.get(a, {}).items() if k[0] in paths and v is not None]
                row.append(paired.shown(paired.statistics.median(values)) if values else 'none')
            for o in others:
                one, two = by.get(first, {}), by.get(o, {})
                pairs = [(k[0], k[1], one[k], two[k]) for k in sorted(one.keys() & two.keys())
                         if k[0] in paths and one[k] is not None and two[k] is not None]
                text, differs = cell(pairs)
                row.append(text)
                counts.append(str(len(pairs)))
                if len(pairs) >= MIN_PAIRS and (whole or len(groups) == 1):
                    compared += 1
                    clear += differs
                if with_marks:
                    row.append(cell([p for p in pairs if (p[0], p[1]) not in marked[first] | marked[o]])[0])
            lines.append(f'| {measure} | ' + ' | '.join(row) + f' | {" / ".join(counts)} |')
    lines += ['', '### Crashes and failures', '', '| Arm | Rounds | Without a boot | Rounds with a crash in Android | Crashes in Android | Problems |', '| --- | --- | --- | --- | --- | --- |']
    boots = data.get('cold boot, s', {})
    for a in labels:
        total = [sum(v or 0 for v in data.get(m, {}).get(a, {}).values()) for m in COUNTS]
        lines.append(f'| {a} | {len(boots.get(a, {}))} | {sum(v is None for v in boots.get(a, {}).values())} | {len(marked[a])} | {total[0]:.0f} | {total[1]:.0f} |')
    for a in labels:
        for path, n in sorted(marked[a]):
            lines += ['', f'Marked: round {n} of {a} in `{os.path.basename(path)}`.']
    lines += ['', f'{clear} of {compared} comparisons{" over all runners" if len(cpus) > 1 else ""} have an interval that leaves out zero. '
              f'Between equal arms about {compared * 0.05:.1f} would, by chance.', '', 'GitHub runner, not publishable.']
    return lines


def main(argv):
    if not argv or argv[0] not in ('arms', 'report') or argv == ['report']:
        sys.exit(__doc__)
    if argv[0] == 'arms':
        try:
            print('\n'.join('\t'.join(a) for a in arms(argv[1:])))
        except ValueError as e:
            sys.exit(f'driver-compare: {e}')
        return
    results = []
    for path in argv[1:]:
        with open(path) as f:
            results.append((path, json.load(f)))
    if not any(r['samples'] for _, r in results):
        sys.exit('driver-compare: the results hold no measurement')
    print('\n'.join(['## Drivers and renderers compared', *tables(results)]))


if __name__ == '__main__':
    main(sys.argv[1:])
