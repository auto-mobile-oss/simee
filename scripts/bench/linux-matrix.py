#!/usr/bin/env python3
"""The Linux KVM matrix: which cells run, each cell's comparison, and the table across cells.

    python3 -I scripts/bench/linux-matrix.py plan [--filter SPEC] [--github-output FILE]
    python3 -I scripts/bench/linux-matrix.py cell --cell JSON --result FILE --out FILE
    python3 -I scripts/bench/linux-matrix.py aggregate --out-json FILE CELL.json...
    python3 -I scripts/bench/linux-matrix.py test

Run by .github/workflows/bench-linux-matrix.yml: emu against the stock emulator on GitHub's x86_64
runner with nested KVM, one configuration (API level, image tag, vCPUs and RAM, renderer) per job,
both arms in the same job (scripts/bench/linux-kvm.sh --arms "emu stock").

`plan` prints the cells as the workflow's matrix (`{"include": [...]}`) and, on stderr, which
cells were left out and why. SPEC narrows the default cells: space- or semicolon-separated
`key=v1,v2` terms over `api`, `tag` (default, google_apis), `shape` (2x2048, 4x4096: vCPUs x MB)
and `gpu` (auto: each tool's own choice; swiftshader_indirect). An API the default leaves out
(30, 33: below) runs only when `api=` names it. More than MAX_CELLS cells is refused.

`cell` reads one linux-kvm.sh result and writes the cell's JSON (per measure and arm: n, median,
p95, and simee's median over stock's) and prints its Markdown. `aggregate` reads every cell's JSON
and prints one table, cells by measures, and writes the same as JSON.

Every number this writes is labeled LABEL: a hosted runner is a shared VM, so no run passes the
quiet-host protocol (docs/research/bench-protocol.md) and none enters docs/benchmarks.md.
"""
import json
import os
import re
import sys

LABEL = 'GitHub runner, nested KVM, x86_64, not publishable'
EMU = 'emu-kvm'
STOCK = 'SDK emulator'
MAX_CELLS = 20
APIS = ('30', '33', '34', '35', '36')
TAGS = ('default', 'google_apis')
SHAPES = ('2x2048', '4x4096')
GPUS = ('auto', 'swiftshader_indirect')
# APIs the default matrix leaves out, and why. Each is still a cell when `api=` names it.
PRUNED_APIS = {
    '30': 'emu software mode (Linux, QEMU with KVM) offers graphics over virtio-gpu only, and API 29-33 images '
          'draw over the goldfish opengles pipe, which crates/emu-vmm/src/soft.rs does not serve: no boot to '
          'sys.boot_completed is expected. A probe: run with api=30',
    '33': 'the same as API 30 (API 31-33 draw over the opengles pipe too, docs/android.md). A probe: run with api=33',
}
# The explicit-renderer cells: emu always renders on SwiftShader in software mode, so the only
# question is the stock emulator with -gpu swiftshader_indirect against its own default. One shape
# and tag keeps the total near 15.
GPU_RULE = ('default', '4x4096')

# Short column names for the cross-cell table, in table order. Measures not here go in the JSON only.
COLUMNS = [
    ('cold boot: launch until sys.boot_completed, s', 'cold boot, s'),
    ('cold boot: launch until adb lists the device, s', 'cold adb, s'),
    ('warm boot: launch until sys.boot_completed, s', 'warm boot, s'),
    ('warm boot: launch until adb lists the device, s', 'warm adb, s'),
    ('cold boot: peak RSS of the process tree, MB', 'cold peak RSS, MB'),
    ('memory: RSS of the process tree, MB', 'RSS settled, MB'),
    ('memory: PSS of the process tree, MB', 'PSS settled, MB'),
    ('idle host CPU', 'idle CPU, % core'),
    ('screenshot via adb: p50, ms', 'adb screencap p50, ms'),
    ('screenshot, each tool', 'screenshot: simee vs stock adb p50, ms'),
    ('frame time p50, ms', 'frame p50, ms'),
    ('janky frames, %', 'janky, %'),
]
# `simee screenshot` runs on emu only; the table sets it beside stock's adb screencap, each tool's
# own way to take a screenshot.
SIMEE_SHOT = 'screenshot via simee: p50, ms'
ADB_SHOT = 'screenshot via adb: p50, ms'


def cell_id(c):
    return f"api{c['api']}-{c['tag']}-{c['cores']}x{c['ram']}" + ('' if c['gpu'] == 'auto' else f"-{c['gpu']}")


def parse_filter(spec):
    """{key: set(values)} from `api=34,35 tag=default`; raises ValueError on an unknown key or value."""
    allowed = {'api': APIS, 'tag': TAGS, 'shape': SHAPES, 'gpu': GPUS}
    out = {}
    for term in re.split(r'[;\s]+', (spec or '').strip()):
        if not term:
            continue
        key, eq, vals = term.partition('=')
        if not eq or key not in allowed:
            raise ValueError(f'filter term {term!r}: expected one of {", ".join(allowed)} as key=v1,v2')
        values = {v for v in vals.split(',') if v}
        bad = values - set(allowed[key])
        if not values or bad:
            raise ValueError(f'filter {key}: {", ".join(sorted(bad)) or "no value"} not in {", ".join(allowed[key])}')
        out.setdefault(key, set()).update(values)
    return out


def plan(spec=''):
    """(cells, left_out): the cells to run and [(description, reason)] for the ones left out."""
    f = parse_filter(spec)
    cells, left_out = [], []
    for api in APIS:
        if api in PRUNED_APIS and api not in f.get('api', ()):
            left_out.append((f'API {api}, every configuration', PRUNED_APIS[api]))
            continue
        for tag in TAGS:
            for shape in SHAPES:
                for gpu in GPUS:
                    if gpu != 'auto' and (tag, shape) != GPU_RULE:
                        continue
                    if any(k in f and v not in f[k] for k, v in (('api', api), ('tag', tag), ('shape', shape), ('gpu', gpu))):
                        continue
                    cores, ram = shape.split('x')
                    c = {'api': api, 'tag': tag, 'cores': int(cores), 'ram': int(ram), 'gpu': gpu}
                    c['id'] = cell_id(c)
                    cells.append(c)
    left_out.append(('-gpu swiftshader_indirect beyond the default tag at 4x4096',
                     'emu renders on SwiftShader in software mode whatever -gpu says, so the explicit cells test only '
                     "the stock emulator's renderer choice; one tag and shape per API keeps the total near 15"))
    if len(cells) > MAX_CELLS:
        raise ValueError(f'{len(cells)} cells: more than {MAX_CELLS}; narrow the filter (the account shares its concurrency)')
    if not cells:
        raise ValueError(f'the filter {spec!r} leaves no cell')
    return cells, left_out


def _arm(result, arm, metric):
    sp = result.get('spread', {}).get(arm, {}).get(metric)
    if sp:
        return {'n': sp['n'], 'median': sp['p50'], 'p95': sp['p95'], 'noisy': sp.get('noisy', False)}
    return None


def _metric_names(result):
    names = []
    for s in result.get('samples', []):
        if s['metric'] not in names:
            names.append(s['metric'])
    return names


def cell(c, result):
    """The cell's comparison from one linux-kvm.sh result."""
    measures = {}
    for m in _metric_names(result):
        e, s = _arm(result, EMU, m), _arm(result, STOCK, m)
        failed = {arm: sum(1 for x in result.get('samples', []) if x['arm'] == arm and x['metric'] == m
                           and not isinstance(x['value'], (int, float))) for arm in (EMU, STOCK)}
        ratio = None
        if e and s and s['median']:
            ratio = e['median'] / s['median']
        measures[m] = {'simee': e, 'stock': s, 'ratio': ratio, 'failed': failed}
    # simee's screenshot path against stock's (adb screencap): each tool's own way to take one.
    e, s = _arm(result, EMU, SIMEE_SHOT), _arm(result, STOCK, ADB_SHOT)
    if e and s:
        measures['screenshot, each tool\'s own path (simee screenshot vs adb screencap): p50, ms'] = {
            'simee': e, 'stock': s, 'ratio': e['median'] / s['median'] if s['median'] else None, 'failed': {}}
    rec = result.get('record', {})
    runner = result.get('runner', {})
    return {
        'cell': c, 'label': LABEL, 'rounds': rec.get('rounds'), 'commit': rec.get('commit'),
        'date': rec.get('date'), 'publishable': False,
        'not_publishable': rec.get('not_publishable', []) or ['a hosted runner'],
        'runner': {k: runner.get(k) for k in ('cpu_model', 'cpus', 'mem_total_gb', 'hypervisor_vendor', 'kernel',
                                               'runner_image', 'load_avg', 'github_run_url')},
        'note': result.get('note', ''), 'measures': measures,
    }


def _f(v):
    if v is None:
        return ''
    if abs(v) >= 100:
        return f'{v:.0f}'
    return f'{v:.1f}' if abs(v) >= 10 else f'{v:.2f}'


def _arm_cell(a, failed=0):
    if not a:
        return f'failed x{failed}' if failed else ''
    s = f"{_f(a['median'])} (p95 {_f(a['p95'])}, n={a['n']}{', noisy' if a['noisy'] else ''})"
    return s + (f', failed x{failed}' if failed else '')


def cell_markdown(out):
    c = out['cell']
    r = {k: ('' if v is None else v) for k, v in out['runner'].items()}
    lines = [f"### {c['id']}: API {c['api']} {c['tag']} x86_64, {c['cores']} vCPUs, {c['ram']} MB, -gpu {c['gpu']}", '',
             f'**{LABEL}.** Runner: {r.get("cpu_model")}, {r.get("cpus")} CPUs, {r.get("mem_total_gb")} GB, '
             f'{r.get("hypervisor_vendor") or "no hypervisor vendor"}, kernel {r.get("kernel")}, image {r.get("runner_image")}, '
             f'load {" ".join(r.get("load_avg") or [])}. {out["rounds"]} rounds, simee {out["commit"]}, {out["date"]}.', '',
             '| Measure | simee (emu): median (p95, n) | stock: median (p95, n) | simee / stock |',
             '| --- | --- | --- | --- |']
    for m, v in out['measures'].items():
        f = v.get('failed', {})
        ratio = '' if v['ratio'] is None else f"{v['ratio']:.2f}"
        lines.append(f"| {m} | {_arm_cell(v['simee'], f.get(EMU, 0))} | {_arm_cell(v['stock'], f.get(STOCK, 0))} | {ratio} |")
    lines += ['', 'simee / stock is the ratio of the medians: below 1 means simee is lower (faster, smaller, '
              'cheaper) on every measure except frames rendered.',
              'Not publishable: ' + '; '.join(out['not_publishable'])]
    return '\n'.join(lines)


def aggregate(cells):
    """(markdown, json) for every cell's comparison: one row per cell, one column per measure."""
    cells = sorted(cells, key=lambda o: o['cell']['id'])
    cols = COLUMNS
    head = '| Cell | Runner CPU | ' + ' | '.join(s for _, s in cols) + ' |'
    lines = [f'## emu against the stock emulator: the Linux KVM matrix ({LABEL})', '',
             'Each entry is simee / stock medians, then the ratio. Below 1: simee is lower (faster, smaller, cheaper). '
             'A blank is a measure that cell has no number for in one of the arms.', '',
             head, '|' + ' --- |' * (len(cols) + 2)]
    table = []
    for o in cells:
        row = {'cell': o['cell']['id'], 'runner_cpu': o['runner'].get('cpu_model'), 'measures': {}}
        entries = []
        for full, short in cols:
            m = next((k for k in o['measures'] if k.startswith(full)), None)
            v = o['measures'].get(m) if m else None
            if v and v['simee'] and v['stock']:
                ratio = v['ratio']
                entries.append(f"{_f(v['simee']['median'])} / {_f(v['stock']['median'])} "
                               f"({'' if ratio is None else f'{ratio:.2f}x'})")
                row['measures'][short] = {'simee': v['simee']['median'], 'stock': v['stock']['median'], 'ratio': ratio}
            else:
                entries.append('')
        lines.append(f"| {o['cell']['id']} | {o['runner'].get('cpu_model') or ''} | " + ' | '.join(entries) + ' |')
        table.append(row)
    lines += ['', f'{len(cells)} cells. Per-cell detail (p95, n, every measure) is in each cell\'s job summary and JSON. '
              'The runner CPU model varies within one run of the workflow: compare a cell\'s two arms, which ran on '
              'one runner, before comparing cells.']
    return '\n'.join(lines), {'label': LABEL, 'cells': table}


def _opts(args):
    opts = {}
    while args:
        k = args.pop(0)
        if not k.startswith('--') or not args:
            raise SystemExit(f'bad argument {k}')
        opts[k[2:]] = args.pop(0)
    return opts


def selftest():
    """Checks on fixtures; exits non-zero on the first failure."""
    cells, left = plan('')
    assert len(cells) == 15, len(cells)
    assert {c['api'] for c in cells} == {'34', '35', '36'}
    assert sum(c['gpu'] != 'auto' for c in cells) == 3
    assert any('API 30' in d for d, _ in left) and any('API 33' in d for d, _ in left)
    assert len({c['id'] for c in cells}) == 15, 'ids are unique'
    cells, _ = plan('api=30 shape=4x4096 gpu=auto')
    assert [c['id'] for c in cells] == ['api30-default-4x4096', 'api30-google_apis-4x4096'], cells
    cells, _ = plan('api=36;tag=default')
    assert [c['id'] for c in cells] == ['api36-default-2x2048', 'api36-default-4x4096',
                                        'api36-default-4x4096-swiftshader_indirect'], cells
    for bad in ('api=29', 'size=big', 'tag=', 'api'):
        try:
            plan(bad)
        except ValueError:
            continue
        raise AssertionError(f'{bad!r} was accepted')
    try:
        plan('api=30,33,34,35,36')
        raise AssertionError('25 cells were accepted')
    except ValueError as e:
        assert 'more than' in str(e)

    def sp(vals):
        v = sorted(vals)
        return {'n': len(v), 'p50': v[len(v) // 2], 'p95': v[-1], 'noisy': False}
    boot = 'cold boot: launch until sys.boot_completed, s'
    result = {
        'samples': [{'round': 1, 'arm': EMU, 'metric': boot, 'value': 20.0},
                    {'round': 1, 'arm': STOCK, 'metric': boot, 'value': 'failed'},
                    {'round': 2, 'arm': STOCK, 'metric': boot, 'value': 40.0},
                    {'round': 1, 'arm': EMU, 'metric': SIMEE_SHOT, 'value': 20.0},
                    {'round': 1, 'arm': EMU, 'metric': ADB_SHOT, 'value': 800.0},
                    {'round': 1, 'arm': STOCK, 'metric': ADB_SHOT, 'value': 400.0}],
        'spread': {EMU: {boot: sp([20.0]), SIMEE_SHOT: sp([20.0]), ADB_SHOT: sp([800.0])},
                   STOCK: {boot: sp([40.0]), ADB_SHOT: sp([400.0])}},
        'record': {'rounds': 2, 'commit': 'abc', 'date': 'today', 'not_publishable': ['the quiet gate did not run']},
        'runner': {'cpu_model': 'AMD EPYC 7763', 'cpus': 4},
    }
    c = {'api': '36', 'tag': 'default', 'cores': 4, 'ram': 4096, 'gpu': 'auto', 'id': 'api36-default-4x4096'}
    out = cell(c, result)
    assert out['measures'][boot]['ratio'] == 0.5
    assert out['measures'][boot]['failed'] == {EMU: 0, STOCK: 1}
    assert out['measures'][ADB_SHOT]['ratio'] == 2.0
    assert out['measures'][SIMEE_SHOT]['ratio'] is None, 'stock has no simee screenshot'
    own = [k for k in out['measures'] if k.startswith('screenshot, each tool')]
    assert own and out['measures'][own[0]]['ratio'] == 0.05
    md = cell_markdown(out)
    assert LABEL in md and '| 0.50 |' in md and 'failed x1' in md, md
    md, js = aggregate([out, out])
    assert LABEL in md and '20.0 / 40.0 (0.50x)' in md and '20.0 / 400 (0.05x)' in md, md
    assert js['cells'][0]['measures']['cold boot, s']['ratio'] == 0.5
    print('linux-matrix.py: self-test passed')
    return 0


def main():
    args = sys.argv[1:]
    if not args or args[0] in ('-h', '--help'):
        print(__doc__.strip())
        return 0
    cmd = args.pop(0)
    if cmd == 'test':
        return selftest()
    if cmd == 'plan':
        o = _opts(args)
        try:
            cells, left = plan(o.get('filter', ''))
        except ValueError as e:
            print(f'linux-matrix.py: {e}', file=sys.stderr)
            return 2
        matrix = json.dumps({'include': cells})
        print(matrix)
        for d, why in left:
            print(f'left out: {d}: {why}', file=sys.stderr)
        if o.get('github-output'):
            with open(o['github-output'], 'a') as f:
                f.write(f'matrix={matrix}\ncount={len(cells)}\n')
        if o.get('markdown'):
            with open(o['markdown'], 'a') as f:
                f.write(f'### Linux KVM matrix plan ({LABEL})\n\n{len(cells)} cells: '
                        + ', '.join(c['id'] for c in cells) + '\n\nLeft out:\n\n'
                        + ''.join(f'- {d}: {why}\n' for d, why in left))
        return 0
    if cmd == 'cell':
        o = _opts(args)
        with open(o['result']) as f:
            result = json.load(f)
        out = cell(json.loads(o['cell']), result)
        with open(o['out'], 'w') as f:
            json.dump(out, f, indent=1)
            f.write('\n')
        print(cell_markdown(out))
        return 0
    if cmd == 'aggregate':
        if len(args) < 2 or args[0] != '--out-json':
            print('usage: aggregate --out-json FILE CELL.json...', file=sys.stderr)
            return 2
        out_json, paths = args[1], args[2:]
        cells = []
        for p in paths:
            with open(p) as f:
                cells.append(json.load(f))
        md, js = aggregate(cells)
        os.makedirs(os.path.dirname(os.path.abspath(out_json)), exist_ok=True)
        with open(out_json, 'w') as f:
            json.dump(js, f, indent=1)
            f.write('\n')
        print(md)
        return 0
    print(f'unknown command {cmd}', file=sys.stderr)
    return 2


if __name__ == '__main__':
    sys.exit(main())
