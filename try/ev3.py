"""Guest events of one boot, in seconds of guest time, and a table over all boots."""
import os
import re
import statistics
import sys
from datetime import datetime

P = [('alloc_start', r"starting service 'vendor\.graphics\.allocator"),
     ('alloc_reg', r"Found android\.hardware\.graphics\.allocator\.IAllocator/default"),
     ('sf_start', r"starting service 'surfaceflinger'"),
     ('dlkm_start', r"starting service 'vendor\.dlkm_loader'"),
     ('gpu_ready', r"\[drm\] Initialized virtio_gpu")]
COLS = ['image', 'arm', 'phase', 'load', 'round', 'boot_ms', 'alloc_crash', 're_abort', 'gpu_ready_s', 'alloc_start_s', 'alloc_reg_s',
        'dlkm_start_s', 'dlkm_ready', 'transport', 'kernel', 'cpu']


def rd(d, n):
    try:
        return open(os.path.join(d, n), errors='replace').read()
    except OSError:
        return ''


if sys.argv[1] == '--summary':
    rows = [dict(zip(COLS, l.rstrip('\n').split('\t'))) for f in sys.argv[2:] for l in open(f) if l.strip()]
    g = {}
    for r in rows:
        g.setdefault((r['image'], r['arm'], r['phase'], r['load']), []).append(r)
    print('| image | arm | boot | busy loops | boots | no boot | allocator crashed | SF aborted | allocator before driver | median s | dlkm ready |')
    print('|' + ' --- |' * 11)
    for k, v in sorted(g.items()):
        t = [int(r['boot_ms']) / 1000 for r in v if r['boot_ms'] != '-']
        late = [r for r in v if '-' not in (r['alloc_reg_s'], r['gpu_ready_s']) and float(r['alloc_reg_s']) < float(r['gpu_ready_s'])]
        cells = [*k, len(v), len(v) - len(t), sum(r['alloc_crash'] != '0' for r in v), sum(r['re_abort'] != '0' for r in v), len(late),
                 f'{statistics.median(t):.1f}' if t else '-', sum(r['dlkm_ready'] == 'true' for r in v)]
        print('| ' + ' | '.join(map(str, cells)) + ' |')
    sys.exit()

d, image, arm, phase, load, rnd, took = sys.argv[1:8]
lc, dm, props, mods = rd(d, 'logcat.txt'), rd(d, 'dmesg.txt'), rd(d, 'props.txt'), rd(d, 'modules.txt')
ev = {}
for l in dm.splitlines():
    m = re.match(r'\[\s*(\d+\.\d+)\]', l)
    for n, r in P:
        if m and n not in ev and re.search(r, l):
            ev[n] = float(m.group(1))
e2 = {}
for l in lc.splitlines():
    m = re.match(r'(\d\d-\d\d \d\d:\d\d:\d\d\.\d+)', l)
    for n, r in P:
        if m and n not in e2 and re.search(r, l):
            e2[n] = datetime.strptime('2026-' + m.group(1), '%Y-%m-%d %H:%M:%S.%f').timestamp()
if len(e2) > len(ev):  # dmesg's buffer didn't reach back: the log's clock, from its first event
    ev = {k: v - min(e2.values()) for k, v in e2.items()}


def prop(n):
    m = re.search(r'\[' + re.escape(n) + r'\]: \[(.*?)\]', props)
    return m.group(1) if m else '-'


def at(n):
    return f'{ev[n]:.2f}' if n in ev else '-'


cpu = next((l.split(':', 1)[1].strip() for l in open('/proc/cpuinfo') if l.startswith('model name')), '-')
kern = next((l for l in mods.splitlines() if re.match(r'\d+\.\d+\.', l)), '-')
print('\t'.join([image, arm, phase, load, rnd, took, str(lc.count('Cmdline: /vendor/bin/hw/android.hardware.graphics.allocator')),
                 str(lc.count('Could not initialize Vulkan RenderEngine')), at('gpu_ready'), at('alloc_start'), at('alloc_reg'), at('dlkm_start'),
                 prop('vendor.dlkm.modules.ready'), prop('ro.boot.hardware.gltransport'), kern, cpu]))
