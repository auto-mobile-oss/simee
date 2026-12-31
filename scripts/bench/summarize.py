#!/usr/bin/env python3
"""The host record and the result format every scripts/bench/ benchmark shares.

    python3 -I scripts/bench/summarize.py host                       # this host, as JSON
    python3 -I scripts/bench/summarize.py finish --name NAME --samples FILE --host-start FILE
        --host-end FILE --out FILE [--args TEXT] [--arms a,b] [--note TEXT] [--renderers FILE]

    python3 -I scripts/bench/summarize.py check FILE...    # is each result publishable?

BENCH_NOT_PUBLISHABLE=WHY, set by a script for `finish`, keeps a run out of the published tables for a reason of its
own (arm64-trap.sh: a hosted runner, or a VM).

`host` records what a number depends on: the machine's model and chip, the OS and its version,
the CPU count (logical and physical), memory, the 1-minute load average (from `spectra load
-json` when spectra is installed, else the kernel's), the thermal state and power source (what
quiet.sh reads), simee's commit (with `-dirty` for uncommitted changes), with the time, and on
macOS the memory state a busy host is read beside: the pressure level (`memory_pressure`'s, from
kern.memorystatus_vm_pressure_level), the compressor (`vm_stat`'s pages stored in and occupied by
it, MB), swap used (vm.swapusage) and swapouts.

`finish` reads the samples a benchmark recorded, one per line, tab-separated:
`round arm metric value load1`, and writes one JSON file (the host at the start and the end,
every sample, each arm's median per metric, and each measure's spread: p50, p95, IQR, standard
deviation and whether it is over its noise budget, scripts/bench/noise-budgets.tsv) and prints the
Markdown table the docs use: one row per metric, one column per arm, each cell the median with the
runs in brackets. A value that isn't a number (`never`, `timeout`) is kept as a run and left out of
the median. Beside the JSON it writes `<name>-<time>.host.json`: the host record (bench name and
version, rounds, commit, machine, load, thermal state and power at the start and the end, the
quiet gate's outcome) and whether the run is publishable: it passed the gate, ran three or more
rounds, has no noisy measure, and the host was not under thermal pressure or on battery at the
end. A run with `--load` (lib.sh: a busy host on purpose, BENCH_LOAD) records the load and is
never publishable. `--renderers` names a file of `arm<tab>renderer` lines, one per boot
(lib.sh's bench_renderer): the record keeps each arm's, and an arm that ran on more than one is not
publishable. Only publishable results go into the published tables; `check` says which are, and how many
values it judged.

`--round-range 1` is for a benchmark that times one command many times in each round (lib.sh's
BENCH_ROUND_RANGE). It adds to the check of all calls' IQR: a measure is also noisy when its rounds'
medians differ, largest minus smallest, by more than its noise budget. It needs ROUND_RANGE_MIN
rounds, and a call that failed makes the run not publishable. The table then shows each round's
median and the middle half of the calls; every call is in `samples`.

`--or-range GLOB` names the metrics (case ignored) that may scatter by their nature, such as a call
after an idle moment. Each is judged like any other. When one arm's is noisy, the metric is no
benchmark row for *any* arm: the table gives every arm's middle half and largest value, marked as
not a benchmark row, the record lists it under `ranges`, and it doesn't keep the other rows out.
Everything else that makes a run not publishable still counts for it.

A Python benchmark that reports many small steps may name the values it publishes (`finish`'s `published`): only those
are judged and written to the result, and the rest goes to `<name>-<time>-causes.json`, which is never published. The
list is in the script, committed before the run (docs/research/bench-protocol.md).

Benchmarks written in Python load this file with importlib (python3 -I leaves the script's own
directory off sys.path), so there is one copy of the format.
"""
import datetime
import fnmatch
import hashlib
import json
import math
import os
import platform
import shutil
import statistics
import subprocess
import sys

REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
HERE = os.path.dirname(os.path.abspath(__file__))
QUIET_SH = os.path.join(HERE, 'quiet.sh')
BUDGETS = os.path.join(HERE, 'noise-budgets.tsv')
MIN_ROUNDS = 3
# Rounds the check of the rounds' range needs: three show too little of a drift.
ROUND_RANGE_MIN = 5


def _run(*cmd, timeout=20):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=timeout).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return ''


def load1():
    """The 1-minute load average and where it came from."""
    if shutil.which('spectra'):
        try:
            return float(json.loads(_run('spectra', 'load', '-json', timeout=30))['load1']), 'spectra'
        except (ValueError, KeyError, TypeError):
            pass
    return round(os.getloadavg()[0], 2), 'loadavg'


def facts():
    """What quiet.sh reads off this host (thermal, power, ...) as a dict; empty when it can't run."""
    out = _run('bash', QUIET_SH, 'facts', timeout=60)
    return dict(line.split('=', 1) for line in out.splitlines() if '=' in line)


def quiet_gate(disabled=False, targets=()):
    """The quiet-host gate for a benchmark written in Python: waits for a quiet host and sets
    BENCH_GATE_STATUS (which `finish` records), or exits with status 4 when the host stays busy.
    `disabled` is --no-quiet-gate. `targets` are devices the run measures that were already running
    (UDIDs, AVD names, emulator-PORT serials): the gate doesn't count them as foreign."""
    if disabled:
        os.environ['BENCH_GATE_STATUS'] = 'disabled (--no-quiet-gate)'
        return os.environ['BENCH_GATE_STATUS']
    env = dict(os.environ, BENCH_QUIET_WHO=os.path.basename(sys.argv[0]),
               BENCH_QUIET_TARGETS=' '.join(targets))
    r = subprocess.run(['bash', QUIET_SH, 'gate'], env=env, stdout=subprocess.PIPE, text=True)
    if r.returncode:
        sys.exit(4)
    os.environ['BENCH_GATE_STATUS'] = r.stdout.strip()
    return os.environ['BENCH_GATE_STATUS']


PRESSURE_LEVELS = {'1': 'normal', '2': 'warn', '4': 'critical'}


def parse_memory(level, vm_stat, swapusage):
    """The memory state from `sysctl -n kern.memorystatus_vm_pressure_level`, `vm_stat` and
    `sysctl -n vm.swapusage` output: pressure level, compressed and compressor MB, swapouts, swap
    used MB. A field whose source didn't parse is left out."""
    m = {}
    level = (level or '').strip()
    if level:
        m['pressure'] = PRESSURE_LEVELS.get(level, level)
    page, pages = 0, {}
    for line in (vm_stat or '').splitlines():
        if 'page size of' in line:
            try:
                page = int(line.split('page size of')[1].split()[0])
            except (IndexError, ValueError):
                pass
        key, _, val = line.partition(':')
        try:
            pages[key.strip().strip('"')] = int(val.strip().rstrip('.'))
        except ValueError:
            pass
    if page:
        for key, name in (('Pages stored in compressor', 'compressed_mb'), ('Pages occupied by compressor', 'compressor_mb')):
            if key in pages:
                m[name] = round(pages[key] * page / 2**20, 1)
    if 'Swapouts' in pages:
        m['swapouts'] = pages['Swapouts']
    for part in (swapusage or '').split('  '):
        k, _, v = part.strip().partition(' = ')
        if k == 'used' and v.endswith('M'):
            try:
                m['swap_used_mb'] = round(float(v[:-1]), 1)
            except ValueError:
                pass
    return m


def memory():
    """This host's memory state (parse_memory); empty off macOS."""
    if sys.platform != 'darwin':
        return {}
    return parse_memory(_run('sysctl', '-n', 'kern.memorystatus_vm_pressure_level'), _run('vm_stat'),
                        _run('sysctl', '-n', 'vm.swapusage'))


def _physical_cores():
    cores = set()
    base = '/sys/devices/system/cpu'
    try:
        for d in os.listdir(base):
            if d.startswith('cpu') and d[3:].isdigit():
                try:
                    cores.add((open(f'{base}/{d}/topology/physical_package_id').read().strip(),
                               open(f'{base}/{d}/topology/core_id').read().strip()))
                except OSError:
                    pass
    except OSError:
        pass
    return len(cores) or os.cpu_count()


def host():
    h = {'date': datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')}
    if sys.platform == 'darwin':
        h['model'] = _run('sysctl', '-n', 'hw.model')
        h['cpu'] = _run('sysctl', '-n', 'machdep.cpu.brand_string')
        h['os'] = f"macOS {_run('sw_vers', '-productVersion')} ({_run('sw_vers', '-buildVersion')})"
        h['os_version'] = _run('sw_vers', '-productVersion')
        h['cpus'] = int(_run('sysctl', '-n', 'hw.ncpu') or 0)
        h['cores_physical'] = int(_run('sysctl', '-n', 'hw.physicalcpu') or 0)
        h['mem_gb'] = round(int(_run('sysctl', '-n', 'hw.memsize') or 0) / 2**30, 1)
    else:
        h['model'] = (open('/sys/devices/virtual/dmi/id/product_name').read().strip()
                      if os.path.exists('/sys/devices/virtual/dmi/id/product_name') else platform.machine())
        h['cpu'] = next((l.split(':', 1)[1].strip() for l in open('/proc/cpuinfo') if l.startswith('model name')), platform.machine())
        pretty = ''
        if os.path.exists('/etc/os-release'):
            pretty = next((l.split('=', 1)[1].strip().strip('"') for l in open('/etc/os-release') if l.startswith('PRETTY_NAME=')), '')
        h['os'] = f'{pretty or "Linux"} (kernel {platform.release()})'
        h['os_version'] = f'{pretty or "Linux"}, kernel {platform.release()}'
        h['cpus'] = os.cpu_count()
        h['cores_physical'] = _physical_cores()
        mem = next((int(l.split()[1]) for l in open('/proc/meminfo') if l.startswith('MemTotal:')), 0)
        h['mem_gb'] = round(mem / 2**20, 1)
        h['kvm'] = os.path.exists('/dev/kvm')
    h['load1'], h['load_source'] = load1()
    f = facts()
    h['thermal'] = f.get('thermal', 'unavailable')
    h['thermal_detail'] = f.get('thermal_detail', 'quiet.sh could not run')
    h['power'] = f.get('power', 'unknown')
    h['laptop'] = f.get('laptop') == '1'
    h['memory'] = memory()
    commit = _run('git', '-C', REPO, 'rev-parse', '--short', 'HEAD')
    if commit and _run('git', '-C', REPO, 'status', '--porcelain', '--untracked-files=no'):
        commit += '-dirty'
    h['simee_commit'] = commit or 'unknown'
    return h


def _num(v):
    try:
        return float(v)
    except ValueError:
        return None


def _fmt(v):
    return f'{v:.3f}'.rstrip('0').rstrip('.') if isinstance(v, float) else str(v)


def percentile(values, p):
    """The p-th percentile (0-100) by linear interpolation between closest ranks (numpy's default)."""
    v = sorted(values)
    if not v:
        raise ValueError('no values')
    k = (len(v) - 1) * p / 100
    lo = math.floor(k)
    hi = math.ceil(k)
    return v[lo] + (v[hi] - v[lo]) * (k - lo)


def iqr(values):
    return percentile(values, 75) - percentile(values, 25)


def noise_budget(metric, path=BUDGETS):
    """The largest IQR / p50 `metric` may show, or None when it has no budget. The first matching
    glob of the budgets file wins; BENCH_NOISE_BUDGET replaces them all."""
    env = os.environ.get('BENCH_NOISE_BUDGET')
    if env:
        return float(env)
    name = metric.lower()
    with open(path) as f:
        for line in f:
            if not line.strip() or line.startswith('#'):
                continue
            glob, _, budget = line.rstrip('\n').partition('\t')
            if fnmatch.fnmatchcase(name, glob.lower()):
                return None if budget.strip() == '-' else float(budget)
    return None


def spread(values, budget=None):
    """p50, p95, IQR, standard deviation and relative IQR of the numbers in `values`; `noisy` when
    there are MIN_ROUNDS or more and the relative IQR is over `budget`."""
    n = len(values)
    p50 = percentile(values, 50)
    q = iqr(values)
    rel = (q / abs(p50)) if p50 else (0.0 if q == 0 else math.inf)
    return {'n': n, 'p50': p50, 'p95': percentile(values, 95), 'iqr': q,
            'stddev': statistics.stdev(values) if n > 1 else 0.0,
            'rel_iqr': rel if math.isfinite(rel) else None, 'budget': budget,
            'noisy': bool(budget is not None and n >= MIN_ROUNDS and rel > budget)}


def spreads(samples, arms, metrics, budgets=BUDGETS):
    """{arm: {metric: spread}} over the numeric samples."""
    out = {}
    for arm in arms:
        for m in metrics:
            vals = [_num(str(s['value'])) for s in samples if s['arm'] == arm and s['metric'] == m]
            vals = [v for v in vals if v is not None]
            if vals:
                out.setdefault(arm, {})[m] = spread(vals, noise_budget(m, budgets))
    return out


def _values(samples, arm, metric):
    """{round: the arm's numbers for the metric}, and how many samples were words instead."""
    rounds, words = {}, 0
    for s in samples:
        if s['arm'] == arm and s['metric'] == metric:
            v = _num(str(s['value']))
            if v is None:
                words += 1
            else:
                rounds.setdefault(s['round'], []).append(v)
    return rounds, words


def round_range(samples, spread_by_arm):
    """Adds each measure's `round_medians` and their range over p50 to its spread, marks it noisy when
    that is over its budget, and returns the reasons not to publish. The IQR of all calls misses a
    slow first round: a fifth of the calls is less than the quarter it leaves out."""
    noisy, why = [], []
    for arm in dict.fromkeys(s['arm'] for s in samples):
        for m in dict.fromkeys(s['metric'] for s in samples if s['arm'] == arm):
            rounds, words = _values(samples, arm, m)
            if words:
                why.append(f'{m} ({arm}) {words} calls gave no number')
            if len(rounds) < ROUND_RANGE_MIN:
                why.append(f'{m} ({arm}) has {len(rounds)} rounds with a number (the range of the rounds needs {ROUND_RANGE_MIN})')
            if not rounds:
                continue
            sp = spread_by_arm[arm][m]
            sp['round_medians'] = [statistics.median(v) for _, v in sorted(rounds.items())]
            width = max(sp['round_medians']) - min(sp['round_medians'])
            rel = width / abs(sp['p50']) if sp['p50'] else (0.0 if width == 0 else math.inf)
            sp['rel_round_range'] = rel if math.isfinite(rel) else None
            if sp['budget'] is not None and rel > sp['budget']:
                sp['noisy'] = True
                noisy.append(f"{m} ({arm}) rounds' range/p50 {rel:.2f} over its budget {sp['budget']:.2f}")
    return noisy, why


def script_version(script):
    """`name@sha256[:12]` of the benchmark's own file: a changed method is a changed version."""
    try:
        with open(script, 'rb') as f:
            return f'{os.path.basename(script)}@{hashlib.sha256(f.read()).hexdigest()[:12]}'
    except OSError:
        return os.path.basename(script)


def load_spec(text):
    """The load a --load run measured under (lib.sh's BENCH_LOAD, a JSON object), or None for a
    quiet-host run. Text that isn't a JSON object still marks the run as loaded."""
    if not text:
        return None
    try:
        v = json.loads(text)
    except ValueError:
        return {'unparsed': text}
    return v if isinstance(v, dict) else {'unparsed': text}


def record(name, host_start, host_end, rounds, args, gate, script, noisy, failed=(), load=None):
    """The host record: the machine, its state around the run, what ran, whether it is publishable.
    `failed` names the measures that no round gave a number for (every round says why instead).
    `load` is the load a --load run measured under (load_spec): such a run is never publishable."""
    h, e = host_start, host_end
    reasons = [f'no number: {f}' for f in failed]
    if load is not None:
        reasons.append('a busy host on purpose (--load ' + ', '.join(f'{k} {v}' for k, v in load.items())
                       + '): a busy-host reading for docs/benchmarks-pending.md, never a docs/benchmarks.md row')
    if not gate or not gate.startswith('passed'):
        reasons.append(f'the quiet gate did not run ({gate or "not recorded"})')
    if rounds < MIN_ROUNDS or '--quick' in args.split():
        reasons.append(f'{rounds} round{"s" * (rounds != 1)} (publishing needs {MIN_ROUNDS} or more, and --quick is a smoke test)')
    if noisy:
        reasons.append('noisy: ' + '; '.join(noisy))
    if e.get('thermal') == 'pressure':
        reasons.append(f"thermal pressure at the end of the run ({e.get('thermal_detail')})")
    if e.get('power') == 'battery':
        reasons.append('on battery power at the end of the run')
    return {
        'bench': name, 'bench_version': script_version(script), 'rounds': rounds, 'args': args,
        'date': h.get('date'), 'commit': h.get('simee_commit'),
        'model': h.get('model'), 'chip': h.get('cpu'), 'cores': h.get('cpus'),
        'cores_physical': h.get('cores_physical'), 'mem_gb': h.get('mem_gb'),
        'os': h.get('os'), 'os_version': h.get('os_version'), 'kvm': h.get('kvm'),
        'load1_start': h.get('load1'), 'load1_end': e.get('load1'), 'load_source': h.get('load_source'),
        'thermal_start': h.get('thermal'), 'thermal_end': e.get('thermal'),
        'thermal_detail': h.get('thermal_detail'),
        'power_start': h.get('power'), 'power_end': e.get('power'), 'laptop': h.get('laptop'),
        'quiet_gate': gate or 'not recorded', 'load': load,
        'memory_start': h.get('memory'), 'memory_end': e.get('memory'),
        'publishable': not reasons, 'not_publishable': reasons,
    }


def write_json(path, data):
    """Writes `data` to `path` whole or not at all: a temp file beside it, then a rename, so a run
    killed mid-write (a checkpoint between rounds) never leaves a truncated result."""
    tmp = f'{path}.tmp{os.getpid()}'
    try:
        with open(tmp, 'w') as f:
            json.dump(data, f, indent=1)
            f.write('\n')
        os.replace(tmp, path)
    finally:
        if os.path.exists(tmp):
            os.unlink(tmp)


def read_renderers(path):
    """{arm: the renderers its boots ran, each once}, from lines of `arm<tab>renderer`."""
    by_arm = {}
    with open(path) as f:
        for line in f:
            arm, sep, renderer = line.rstrip('\n').partition('\t')
            if sep and renderer not in by_arm.setdefault(arm, []):
                by_arm[arm].append(renderer)
    return by_arm


CAUSES = 'For finding causes. Not judged by the noise budgets, and never published or quoted.'


def split(samples, published):
    """(the samples of the values `published` names for each arm, the others, the named ones no sample has)."""
    names = {arm: list(published(arm)) for arm in dict.fromkeys(s['arm'] for s in samples)}
    listed = [s for s in samples if s['metric'] in names[s['arm']]]
    there = {(s['arm'], s['metric']) for s in listed}
    return (listed, [s for s in samples if s['metric'] not in names[s['arm']]],
            [f'{metric} ({arm}) was not measured' for arm in names for metric in names[arm] if (arm, metric) not in there])


def finish(name, samples, host_start, host_end, out, args='', arms=None, note='', renderers=None, published=None, reasons=(), rounds_too=False,
           or_range=''):
    """Writes the JSON result to `out` and returns the Markdown table. `samples` are dicts with
    round, arm, metric, value (a number or a word) and load1. `published` answers the names of an arm's values that
    are published: only they are judged, each of them has to be there, and the rest goes to a file of its own.
    `reasons` are the benchmark's own for a run that must not be published as it is. `rounds_too` also
    judges how far the rounds' medians lie apart (round_range). `or_range` is a glob over the metrics that are
    given as a range for every arm when one arm's is noisy."""
    left_out, why = [], list(reasons)
    if published is not None:
        samples, left_out, absent = split(samples, published)
        why += absent
        if str(host_start.get('simee_commit') or '').endswith('-dirty'):
            why.append('uncommitted changes: the list of published values has to be committed before the run')
    order_arms, order_metrics = [], []
    for s in samples:
        if s['arm'] not in order_arms:
            order_arms.append(s['arm'])
        if s['metric'] not in order_metrics:
            order_metrics.append(s['metric'])
    if arms:
        order_arms = [a for a in arms if a in order_arms] + [a for a in order_arms if a not in arms]
    medians = {}
    for arm in order_arms:
        for m in order_metrics:
            vals = [_num(str(s['value'])) for s in samples if s['arm'] == arm and s['metric'] == m]
            vals = [v for v in vals if v is not None]
            if vals:
                medians.setdefault(arm, {})[m] = statistics.median(vals)
    spread_by_arm = spreads(samples, order_arms, order_metrics)
    noisy = [f"{m} ({arm}) IQR/p50 {sp['rel_iqr']:.2f} over its budget {sp['budget']:.2f}" if sp['rel_iqr'] is not None
             else f"{m} ({arm}) IQR over a median of 0"
             for arm, ms in spread_by_arm.items() for m, sp in ms.items() if sp['noisy']]
    if rounds_too:
        apart, unfit = round_range(samples, spread_by_arm)
        noisy += apart
        why += unfit
    ranges = [m for m in order_metrics if or_range and fnmatch.fnmatchcase(m.lower(), or_range.lower())
              and any(ms[m]['noisy'] for ms in spread_by_arm.values() if m in ms)]
    noisy = [n for n in noisy if not any(n.startswith(f'{m} (') for m in ranges)]
    failed = []
    for arm in order_arms:
        for m in order_metrics:
            words = [str(s['value']) for s in samples if s['arm'] == arm and s['metric'] == m]
            if words and m not in medians.get(arm, {}):
                failed.append(f"{m} ({arm}) every round {', '.join(sorted(set(words)))}")
    rounds = max((int(s['round']) for s in samples), default=0)
    rec = record(name, host_start, host_end, rounds, args, os.environ.get('BENCH_GATE_STATUS', ''),
                 os.environ.get('BENCH_SCRIPT') or sys.argv[0], noisy, failed,
                 load_spec(os.environ.get('BENCH_LOAD', '')))
    rec['noisy'] = noisy
    if or_range:
        rec['ranges'] = ranges
    rec['not_publishable'] += why
    rec['publishable'] = not rec['not_publishable']
    rec['judged'] = len({(s['arm'], s['metric']) for s in samples})
    rec['left_out'] = len({(s['arm'], s['metric']) for s in left_out})
    if renderers:
        rec['renderers'] = renderers
        mixed = [f'{arm} ran on more than one renderer: {"; ".join(rs)}' for arm, rs in renderers.items() if len(rs) > 1]
        rec['not_publishable'] += mixed
        rec['publishable'] = not rec['not_publishable']
    result = {'benchmark': name, 'args': args, 'note': note, 'host_start': host_start, 'host_end': host_end,
              'record': rec, 'arms': order_arms, 'medians': medians, 'spread': spread_by_arm, 'samples': samples}
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    write_json(out, result)
    if published is not None:
        write_json(os.path.splitext(out)[0] + '-causes.json', {'benchmark': name, 'never_published': CAUSES, 'samples': left_out})
    write_json(out[:-5] + '.host.json' if out.endswith('.json') else out + '.host.json', rec)
    lines = [f'| Measure | {" | ".join(order_arms)} |', '| --- |' + ' --- |' * len(order_arms)]
    for m in order_metrics:
        cells = []
        for arm in order_arms:
            runs = [str(s['value']) for s in samples if s['arm'] == arm and s['metric'] == m]
            if not runs:
                cells.append('')
                continue
            med = medians.get(arm, {}).get(m)
            head = _fmt(med) if med is not None else runs[0]
            if m in ranges and med is not None:
                vals = [v for r in _values(samples, arm, m)[0].values() for v in r]
                cells.append(f'middle half {percentile(vals, 25):.4g}-{percentile(vals, 75):.4g}, largest {_fmt(max(vals))}')
                continue
            if rounds_too and med is not None:
                sp, (by_round, words) = spread_by_arm[arm][m], _values(samples, arm, m)
                vals = [v for r in by_round.values() for v in r]
                cells.append(f'{head} (rounds {", ".join(_fmt(v) for v in sp["round_medians"])}; middle half of the calls '
                             f'{percentile(vals, 25):.4g}-{percentile(vals, 75):.4g}' + (f'; {words} without a number)' if words else ')'))
                continue
            cells.append(head if len(runs) == 1 else f'{head} ({", ".join(_fmt(_num(r)) if _num(r) is not None else r for r in runs)})')
        name_cell = f'{m} (a range, not a benchmark row)' if m in ranges else m
        lines.append(f'| {name_cell} | {" | ".join(cells)} |')
    h = host_start
    loads = [x.get('load1') for x in (host_start, host_end) if x.get('load1') is not None]
    lines.append('')
    lines.append(f"{name}: {h.get('model')} ({h.get('cpu')}, {h.get('cpus')} CPUs, {h.get('mem_gb')} GB), {h.get('os')}, "
                 f"simee {h.get('simee_commit')}, {h.get('date')}, 1-minute load {'-'.join(_fmt(float(l)) for l in loads)} "
                 f"({h.get('load_source')}); medians of {max((int(s['round']) for s in samples), default=0)} rounds. "
                 f"JSON: {out}")
    if note:
        lines.append(note)
    if renderers:
        lines.append('Renderers: ' + '; '.join(f'{arm}: {" / ".join(rs)}' for arm, rs in renderers.items()) + '.')
    lines.append(f"Quiet gate: {rec['quiet_gate']}; thermal {rec['thermal_start']}, power {rec['power_start']}.")
    if rec['load'] is not None:
        ms, me = rec['memory_start'] or {}, rec['memory_end'] or {}
        mem = '; '.join(f'{k} {_fmt(ms[k]) if k in ms else "?"} -> {_fmt(me[k]) if k in me else "?"}'
                        for k in ('pressure', 'compressor_mb', 'compressed_mb', 'swap_used_mb', 'swapouts')
                        if k in ms or k in me)
        lines.append('BUSY HOST ON PURPOSE (--load): ' + json.dumps(rec['load']) + (f'; memory {mem}' if mem else ''))
    if noisy:
        lines.append('NOISY, spread over budget (keep out of the published tables): ' + '; '.join(noisy))
    if rec['not_publishable']:
        lines.append('NOT PUBLISHABLE: ' + '; '.join(rec['not_publishable']))
    return '\n'.join(lines)


def read_samples(path):
    samples = []
    with open(path) as f:
        for line in f:
            parts = line.rstrip('\n').split('\t')
            if len(parts) < 4:
                continue
            r, arm, metric, value = parts[:4]
            v = _num(value)
            samples.append({'round': int(r), 'arm': arm, 'metric': metric,
                            'value': value if v is None else (int(v) if v.is_integer() and '.' not in value else v),
                            'load1': _num(parts[4]) if len(parts) > 4 and parts[4] else None})
    return samples


def check(paths):
    """Prints whether each result file is publishable; the status is 1 when any isn't."""
    bad = 0
    for path in paths:
        try:
            with open(path) as f:
                data = json.load(f)
            rec = data.get('record', data)
            ok, why = rec['publishable'], list(rec['not_publishable'])
            if rec.get('load') is not None:
                # A --load run is a busy-host reading whatever its other fields say.
                ok = False
                if not any('busy host' in w for w in why):
                    why.append('a busy host on purpose (--load): never a docs/benchmarks.md row')
        except (OSError, ValueError, KeyError) as e:
            ok, why = False, [f'no host record ({e})']
            rec = {}
        left = f', {rec["left_out"]} left out and never published' if rec.get('left_out') else ''
        count = f' ({rec["judged"]} values judged{left})' if 'judged' in rec else ''
        print(f'{"publishable    " if ok else "NOT publishable"} {path}{count}' + ('' if ok else ': ' + '; '.join(why)))
        bad += not ok
    return 1 if bad else 0


def main():
    if len(sys.argv) < 2 or sys.argv[1] in ('-h', '--help'):
        print(__doc__.strip())
        return 0
    if sys.argv[1] == 'host':
        print(json.dumps(host()))
        return 0
    if sys.argv[1] == 'check':
        return check(sys.argv[2:])
    if sys.argv[1] != 'finish':
        print(f'unknown command {sys.argv[1]}', file=sys.stderr)
        return 2
    opts, rest = {}, sys.argv[2:]
    while rest:
        k = rest.pop(0)
        if not k.startswith('--') or not rest:
            print(f'bad argument {k}', file=sys.stderr)
            return 2
        opts[k[2:]] = rest.pop(0)
    samples = read_samples(opts['samples'])
    if not samples:
        print(f"{opts['name']}: no samples recorded", file=sys.stderr)
        return 1
    hs = json.load(open(opts['host-start']))
    he = json.load(open(opts['host-end'])) if os.path.exists(opts.get('host-end', '')) else hs
    arms = [a for a in opts.get('arms', '').split(',') if a]
    print(finish(opts['name'], samples, hs, he, opts['out'], opts.get('args', ''), arms, opts.get('note', ''),
                 read_renderers(opts['renderers']) if 'renderers' in opts else None, rounds_too=opts.get('round-range') == '1',
                 reasons=[r for r in [os.environ.get('BENCH_NOT_PUBLISHABLE')] if r],
                 or_range=opts.get('or-range', '')))
    return 0


if __name__ == '__main__':
    sys.exit(main())
