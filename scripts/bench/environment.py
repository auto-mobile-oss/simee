#!/usr/bin/env python3
"""Reads the desktop's frame log (`SIMEE_FRAME_LOG`, desktop/src/scene/environment.rs; #1384).

    python3 -I scripts/bench/environment.py summary LOG [--warmup N]   one run's measures, TSV
    python3 -I scripts/bench/environment.py steps LOG...               the governor's steps
    python3 -I scripts/bench/environment.py adapter LOG                the GPU that drew it

The log is JSON lines: an `adapter` line when a pane's GPU timer is made, a line per metered frame
(`frame`, `interval_ms`, `cpu_ms`, `gpu_ms`, `render_ms`, `quality`, `pinned`), a `step` line each
time the governor changes quality and a `reset` line when it starts over. `gpu_ms` is the scene
passes' GPU time from timestamp queries, summed over the panes, and arrives 1 to 3 frames after
the frame it measured; `interval_ms` is null when frames are more than 250 ms apart (a still
window waking, or a software rasterizer that slow), and then the governor is not fed.

`summary` prints `metric<TAB>value` lines for scripts/bench/environment.sh's bench_sample. The
first `--warmup` frames (pipelines, first uploads) are left out of the percentiles but not out of
the step count. Percentiles interpolate between ranks, as summarize.py's do.
"""
import json
import sys

BUDGET_MS = 1000.0 / 60.0
QUALITY_CODE = {'low': 0, 'medium': 1, 'high': 2}


def read(path):
    rows = []
    with open(path, encoding='utf-8') as f:
        for n, line in enumerate(f, 1):
            line = line.strip()
            if not line:
                continue
            try:
                rows.append(json.loads(line))
            except json.JSONDecodeError as e:
                raise SystemExit(f'{path}:{n}: not a JSON line: {e}')
    return rows


def percentile(values, p):
    v = sorted(values)
    if not v:
        return None
    k = (len(v) - 1) * p / 100.0
    lo, hi = int(k), min(int(k) + 1, len(v) - 1)
    return v[lo] + (v[hi] - v[lo]) * (k - lo)


def summary(rows, warmup=0):
    """[(metric, value)] for one run."""
    frames = [r for r in rows if 'cpu_ms' in r]
    steps = [r['step'] for r in rows if 'step' in r]
    timed = [r for r in frames if r['frame'] >= warmup] if len(frames) > warmup else frames
    out = []

    def pair(name, key):
        values = [r[key] for r in timed if isinstance(r.get(key), (int, float))]
        if values:
            out.append((f'{name} p50, ms', round(percentile(values, 50), 3)))
            out.append((f'{name} p95, ms', round(percentile(values, 95), 3)))
        return values

    gpu = pair('GPU time', 'gpu_ms')
    pair('CPU time', 'cpu_ms')
    pair('frame interval', 'interval_ms')
    if gpu:
        over = sum(1 for v in gpu if v > BUDGET_MS)
        out.append(('GPU time over 16.7 ms, % of frames', round(100.0 * over / len(gpu), 1)))
    out.append(('GPU samples', len(gpu)))
    out.append(('governor steps', len(steps)))
    last = frames[-1]['quality'] if frames else None
    if last in QUALITY_CODE:
        out.append(('quality at the end (0 low, 2 high)', QUALITY_CODE[last]))
    return out


def step_lines(path, rows):
    out = []
    for r in rows:
        if 'step' in r:
            s = r['step']
            out.append(f"{path}: frame {r['frame']}: {s['from']} -> {s['to']} (frame cost {s['render_ms']:.1f} ms)")
        elif r.get('reset'):
            out.append(f"{path}: frame {r['frame']}: reset (back to high)")
    return out


def adapter(rows):
    a = next((r for r in rows if 'adapter' in r), None)
    if a is None:
        return 'unknown (no adapter line: nothing was metered)'
    ts = 'timestamps' if a.get('timestamps') else 'NO timestamp queries (no GPU time)'
    return f"{a['adapter']} ({a.get('backend', '?')}, {a.get('device_type', '?')}, {a.get('driver', '')}; {ts})"


def main(argv):
    if len(argv) < 3 or argv[1] not in ('summary', 'steps', 'adapter'):
        print(__doc__.strip(), file=sys.stderr)
        return 2
    cmd, args = argv[1], argv[2:]
    if cmd == 'summary':
        warmup = 0
        if '--warmup' in args:
            i = args.index('--warmup')
            warmup = int(args[i + 1])
            del args[i:i + 2]
        for metric, value in summary(read(args[0]), warmup):
            print(f'{metric}\t{value}')
    elif cmd == 'steps':
        lines = [line for p in args for line in step_lines(p, read(p))]
        print('\n'.join(lines) if lines else 'no steps: the governor held its quality (or was never fed: see --help)')
    else:
        print(adapter(read(args[0])))
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv))
