#!/usr/bin/env python3
"""From a prototype's spec to its first frame on host ART, and where the time goes.

    waaagh build run --alone -- python3 -I scripts/bench/prototype-frame.py --simee target/release/simee \\
        --template unshrunk=/path/a.apk --template r8=/path/b.apk [--specs small,chat,network] [--rounds 5]
        [--cold-rounds 1] [--patch] [--sdk DIR] [--out DIR] [--no-quiet-gate] [--quick]
    python3 -I scripts/bench/prototype-frame.py --read RESULT.spans.jsonl      # the table of a run again

Each round, for every spec (`crates/sim-prototype/testdata/bench`, `prototype_specs.py`) and every template, in an
order that turns with the round: `prototype_stamp` makes the spec an app and `host_app` starts it, through a
`simee serve` of this run's own for each template, which is the one that server stamps from. The cases, never mixed:

  cold    nothing kept: simee's compiled native half, the framework read out of the image, the app's copy. In a server
          that ends with the start, since one that stays then makes a boot image, beside the next start
  new     what an agent's next spec meets: the caches are there, the boot image and the template's compiled code among
          them (made before the first round; a start without them ends the run), and the spec and its app are new
  again   the same app once more, in a new process

  patch   (with --patch) a text on the first screen changed in the running app: `prototype` on `host-art`, which needs a
          template that takes its agent's streams. The frames are recorded there, not turned into pixels. Each round is
          the third patch of a new app: patches of one app get faster one after another, so they are no rounds of one thing.
          The first comes a second after the app started, once what the app does only then is over

The parts of a case come from simee's own spans (`SIMEE_CALL_SPANS`, crates/sim-api/src/call_spans.rs): the host's
steps, and in the app's process the program's (crates/emu-hostart/app/src/Spans.kt) and the sections the framework and
Compose mark for a device's trace. Each moment from a request's arrival to the end of the first frame that shows the
spec's own text, rendered, belongs to one part; what no span covers is the row "not explained". The time between the
two calls is the client's and isn't in it, nor is the look for the text, which is this measurement's.

Writes `<out>/prototype-frame-<time>.json` (summarize.py's format), `.spans.jsonl` (every span), `.trace.json` (the
median run of each case, for ui.perfetto.dev) and `.md` (the tables). The caches are this run's own: `--sdk`'s
simee/host-art is cloned into a folder that is deleted at the end.
"""
import argparse
import importlib.util
import json
import os
import pathlib
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
SPECS = os.path.join(REPO, 'crates/sim-prototype/testdata/bench')
PHASES = ['validate', 'send', 'load', 'render']
CASES = ['cold', 'new', 'again', 'patch']


# What a patch changes, on each spec's first screen.
CHANGED = {'small': '/state/minutes', 'chat': '/data/channels/0/name', 'network': '/data/posts/0/text'}
# How many patches a new app gets before the one that counts: they compile and load what a change needs.
PATCHES_BEFORE = 2
# Seconds a new app gets before its first patch. AndroidX loads its emoji font 500 ms after an app starts, about 100 ms of
# work the screen isn't at rest before; without the pause it fell into the patch that counts, in most rounds.
STARTED_S = 1.0


def load(name):
    """A file beside this one as a module: python3 -I leaves this directory off sys.path."""
    spec = importlib.util.spec_from_file_location(name, os.path.join(HERE, name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def ms(ns):
    return ns / 1e6


# Which phase each span of simee's own is part of, and what it is called in the table. A span not here is looked
# through: its parts count, and its own rest is "not explained".
HOST = {
    'parse': ('validate', 'request read'),
    'validate.contract': ('validate', 'contract and limits'),
    'validate.assets': ('validate', 'images read'),
    'validate.capabilities': ('validate', 'capability gates'),
    'validate.plan': ('validate', 'app plan'),
    'stamp.read_template': ('send', 'stamp: template read'),
    'stamp.open_template': ('send', 'stamp: template opened'),
    'stamp.icon': ('send', 'stamp: icon'),
    'stamp.write_app': ('send', 'stamp: app written'),
    'stamp.key': ('send', 'stamp: signing key'),
    'stamp.sign': ('send', 'stamp: signature'),
    'stamp.write_file': ('send', 'stamp: file saved'),
    'stamp.hashes': ('send', 'stamp: hashes for the answer'),
    'start.check': ('send', 'start: checks'),
    'start.runtime': ('send', 'start: runtime opened'),
    'start.framework': ('send', 'start: framework read'),
    'start.native': ('send', 'start: native half'),
    'start.mappable_copy': ('send', 'start: mappable copy, its code unpacked'),
    'copy.read': ('send', 'copy: APK read'),
    'copy.hash': ('send', 'copy: APK hashed'),
    'start.stubs': ('send', 'start: missing natives'),
    'start.sandbox': ('send', 'start: sandbox checked'),
    'spawn': ('send', 'start: process started'),
}
APP = {
    'runner': ('load', 'framework natives and fonts'),
    'framework': ('load', 'framework prepared'),
    'configuration': ('load', 'framework prepared'),
    'permissions': ('load', 'permissions'),
    'parse_apk': ('load', 'APK parsed'),
    'native_libraries': ('load', 'app libraries unpacked'),
    'services': ('load', 'system services'),
    'bind_application': ('load', 'Application'),
    'launch_activity': ('load', 'activity launched'),
    'draw': ('render', 'draw recorded'),
    'pixels': ('render', 'pixels'),
    'pump': ('load', 'main loop, other work'),
}
# The sections of a pump that are the frame's own, by how a name begins.
SECTIONS = [
    ('Recomposer:', ('render', 'composition')),
    ('Compose:', ('render', 'composition')),
    ('AndroidOwner:onMeasure', ('render', 'measure and layout')),
    ('AndroidOwner:measureAndLayout', ('render', 'measure and layout')),
    ('measureAndLayout', ('render', 'measure and layout')),
    ('measure', ('render', 'measure and layout')),
    ('layout', ('render', 'measure and layout')),
    ('traversal', ('render', 'measure and layout')),
    ('Choreographer#doFrame', ('render', 'frame callbacks')),
]
LOOK = 'look'
# The values of each case that are published, and so judged by the noise budgets: fixed before a run and never changed
# after one (docs/research/bench-protocol.md). Every other value is for finding causes. `again` validates no spec.
START = ['send', 'load', 'render', 'first frame', 'settled', 'answered']
PUBLISHED = {
    'cold': ['validate', *START],
    'new': ['validate', *START],
    'again': START,
    'patch': ['first frame with the change', 'last frame with the change', 'simee: patch checked', 'app: answer', 'whole call, the screen at rest'],
}
# In place of a time, for a start that has none.
MISSED = 'missed'
REST = ('', 'not explained')
BOOT = ('load', 'runtime started')
# A turn of the main loop that hardly ran: the app's own thread reads and checks the spec, and nothing can be drawn.
WAIT = ('load', 'main thread idle: the app reads the spec')


def part_of(span):
    """(phase, row) of a span on the path to the first frame, or None for one that is looked through."""
    name = span['name']
    if not span.get('process'):
        return HOST.get(name)
    if name == 'pump' and span['cpu_ns'] < (span['end_ns'] - span['start_ns']) / 2:
        return WAIT
    if name in APP:
        return APP[name]
    return next((part for start, part in SECTIONS if name.startswith(start)), None)


def partition(spans, start, end):
    """{part: ns} of [start, end) by the innermost span that has a part; `LOOK` is one, the rest is `REST`. The spans
    are one thread's, so any two nest or don't meet."""
    marks = sorted({start, end, *(t for s in spans for t in (s['start_ns'], s['end_ns']) if start < t < end)})
    parts = {}
    known = [(s['start_ns'], s['end_ns'], LOOK if s['name'] == LOOK else part_of(s)) for s in spans]
    known = sorted((k for k in known if k[2]), key=lambda k: (k[0], -k[1]))
    open_, i = [], 0
    for a, b in zip(marks, marks[1:]):
        while i < len(known) and known[i][0] <= a:
            open_.append(known[i])
            i += 1
        while open_ and open_[-1][1] <= a:
            open_.pop()
        part = open_[-1][2] if open_ else REST
        parts[part] = parts.get(part, 0) + b - a
    return parts


def add(into, parts):
    for part, ns in parts.items():
        into[part] = into.get(part, 0) + ns


def one(spans, name, process=''):
    return next((s for s in spans if s['name'] == name and s.get('process', '') == process), None)


def published(arm):
    """The names of an arm's values that are published."""
    return PUBLISHED[arm.split()[-1]]


def missed(start):
    """Whether the start ended before a frame showed the spec's text. On an overloaded host the program stops waiting
    while the app still has a frame to draw, so there is no time to the first one."""
    return one(start, 'pixels', 'app') is None


def analyze(stamp, start):
    """What one spec took: `stamp` and `start` are the spans of `prototype_stamp` (None when the app was there) and of
    `host_app`. The parts and the look add up to the time measured."""
    parts = {}
    total = 0
    if stamp:
        whole = one(stamp, 'request')
        add(parts, partition([s for s in stamp if s is not whole], whole['start_ns'], whole['end_ns']))
        total += whole['end_ns'] - whole['start_ns']
    whole, runner, pixels = one(start, 'request'), one(start, 'runner', 'app'), one(start, 'pixels', 'app')
    # The last one: a first run starts a compiler and a listing of the framework's natives before the app.
    spawn = [s for s in start if s['name'] == 'spawn'][-1]
    if not pixels:
        raise ValueError("no frame showed the spec's text")
    host = [s for s in start if not s.get('process') and s is not whole]
    main = [s for s in start if s.get('process') and not s.get('thread')]
    add(parts, partition(host, whole['start_ns'], spawn['end_ns']))
    add(parts, {BOOT: runner['start_ns'] - spawn['end_ns']})
    add(parts, partition(main, runner['start_ns'], pixels['end_ns']))
    look = parts.pop(LOOK, 0)
    settle = one(start, 'settle', 'app')
    looks = sum(s['end_ns'] - s['start_ns'] for s in main if s['name'] == LOOK and s['end_ns'] <= settle['end_ns'])
    own = [s for s in main if s.get('process_cpu_ns') is not None]
    # The program's outermost spans, one after another; the first counts from the process's start.
    outer = [s for s in own if not any(o is not s and o['start_ns'] <= s['start_ns'] and s['end_ns'] <= o['end_ns'] for o in own)]
    return {
        'parts': parts,
        'first_frame': total + pixels['end_ns'] - whole['start_ns'] - look,
        'settled': total + settle['end_ns'] - whole['start_ns'] - looks,
        'answered': total + whole['end_ns'] - whole['start_ns'],
        'look': look,
        'process_cpu': sum(s['process_cpu_ns'] for s in outer if s['end_ns'] <= settle['end_ns']),
        'host_cpu': sum(one(c, 'request')['cpu_ns'] for c in (stamp, start) if c),
    }


def rows(run):
    """[(name, ms)] of one run, the phases with their parts, the rest and the sums."""
    out = []
    for phase in PHASES:
        inside = {row: ns for (p, row), ns in run['parts'].items() if p == phase}
        out.append((phase, ms(sum(inside.values()))))
        out += [(f'{phase}: {row}', ms(ns)) for row, ns in inside.items()]
    out.append((REST[1], ms(run['parts'].get(REST, 0))))
    out += [(name, ms(run[key])) for name, key in [
        ('first frame', 'first_frame'), ('settled', 'settled'), ('answered', 'answered'),
        ('CPU: app process until settled', 'process_cpu'), ('CPU: simee, its calling thread', 'host_cpu'), ('look (not counted)', 'look')]]
    return out


def patched(answer, spans):
    """[(measure, ms)] of a patch to a running app, each from the request's arrival at simee."""
    start = one(spans, 'request')['start_ns']
    check, sent = one(spans, 'patch.check'), [s for s in spans if s['name'] == 'patch.app'][-1]
    screen = answer['screen']
    if not screen or not screen['drawn']:
        raise SystemExit(f'the app drew no frame for the patch: {json.dumps(answer)[:2000]}')
    before = ms(sent['start_ns'] - start)
    return [('first frame with the change', before + screen['first_frame_ms']), ('last frame with the change', before + screen['last_frame_ms']),
            ('simee: patch checked', ms(check['end_ns'] - check['start_ns'])), ('app: answer', ms(sent['end_ns'] - sent['start_ns'])),
            ('whole call, the screen at rest', ms(one(spans, 'request')['end_ns'] - start))]


def change(spec, where, number):
    """A patch of `spec` at the pointer `where`, as (ops, the text the screen then has)."""
    now = spec
    for key in where.split('/')[1:]:
        now = now[int(key)] if isinstance(now, list) else now[key]
    new = 20 + number if isinstance(now, int) else f'{now} {number}'
    return [{'op': 'replace', 'path': where, 'value': new}], str(new)


def patch_new_app(server, spec, images, where, pause=time.sleep):
    """Shows `spec` as a new app and patches it at `where`; the answer to the patch that counts, and its spans."""
    shown, _ = server.call('prototype', {'device': 'host-art', 'action': 'show', 'spec': spec, 'assets': images})
    pause(STARTED_S)
    revision = shown['revision']
    for nth in range(1, PATCHES_BEFORE + 2):
        ops, new = change(spec, where, nth)
        answer, spans = server.call('prototype', {'device': 'host-art', 'action': 'patch', 'id': spec['id'], 'patch': ops, 'base_revision': revision})
        revision = answer['revision']
        if not any(new in t for t in answer['screen']['texts']):
            raise SystemExit(f'{spec["id"]}: the screen does not say {new!r}: {answer["screen"]["texts"][:40]}')
    return answer, spans


def table(samples, arms):
    """Markdown: a row a measure in the order they came, a column an arm, each cell the median and the best."""
    samples = [s for s in samples if s['arm'] in arms]
    names = []
    for phase in PHASES:
        names += [phase] * any(s['metric'] == phase for s in samples) + sorted({s['metric'] for s in samples if s['metric'].startswith(phase + ': ')},
                                  key=lambda m: -max(s['value'] for s in samples if s['metric'] == m))
    names += [m for m in dict.fromkeys(s['metric'] for s in samples) if m not in names]
    lines = [f'| ms, median (best) | {" | ".join(arms)} |', '| --- |' + ' ---: |' * len(arms)]
    for name in names:
        cells = []
        for arm in arms:
            got = [s['value'] for s in samples if s['arm'] == arm and s['metric'] == name and s['value'] != MISSED]
            cells.append(f'{statistics.median(got):.1f} ({min(got):.1f})' if got else '')
        bold = '**' if ': ' not in name else ''
        lines.append(f'| {bold}{name}{bold} | {" | ".join(cells)} |')
    return '\n'.join(lines)


def largest(samples, arm, n=3):
    """The parts of an arm that cost most, as (name, median ms)."""
    parts = {}
    for s in samples:
        if s['arm'] == arm and s['metric'].split(': ')[0] in PHASES and ': ' in s['metric']:
            parts.setdefault(s['metric'], []).append(s['value'])
    return sorted(((name, statistics.median(v)) for name, v in parts.items()), key=lambda p: -p[1])[:n]


def trace(runs):
    """The runs as one trace for ui.perfetto.dev (Chrome's JSON): a process each for simee and the app in it."""
    events = []
    for i, (arm, calls) in enumerate(runs):
        zero = min(s['start_ns'] for c in calls for s in c)
        for c in calls:
            for s in c:
                pid = 10 * i + (2 if s.get('process') else 1)
                e = {'name': s['name'], 'ph': 'X', 'pid': pid, 'tid': s.get('thread', 0), 'ts': (s['start_ns'] - zero) / 1e3,
                     'dur': (s['end_ns'] - s['start_ns']) / 1e3, 'args': {'cpu_ms': ms(s['cpu_ns'])}}
                events.append(e)
        for pid, who in ((10 * i + 1, 'simee'), (10 * i + 2, 'app')):
            events.append({'name': 'process_name', 'ph': 'M', 'pid': pid, 'args': {'name': f'{arm}: {who}'}})
    return {'traceEvents': events, 'displayTimeUnit': 'ms'}


def report(records):
    """(samples, arms, trace) of a run's records: {round, arm, stamp, start}."""
    samples, by_arm = [], {}
    for r in records:
        if 'patch' in r:
            samples += [{'round': r['round'], 'arm': r['arm'], 'metric': name, 'value': round(value, 3), 'load1': r.get('load1')}
                        for name, value in patched(r['answer'], r['patch'])]
            continue
        if missed(r['start']):
            samples.append({'round': r['round'], 'arm': r['arm'], 'metric': 'first frame', 'value': MISSED, 'load1': r.get('load1')})
            continue
        run = analyze(r['stamp'], r['start'])
        by_arm.setdefault(r['arm'], []).append((run['first_frame'], r))
        samples += [{'round': r['round'], 'arm': r['arm'], 'metric': name, 'value': round(value, 3), 'load1': r.get('load1')}
                    for name, value in rows(run)]
    arms = list(dict.fromkeys(s['arm'] for s in samples))
    middle = [(arm, sorted(by_arm[arm], key=lambda x: x[0])[len(by_arm[arm]) // 2][1]) for arm in by_arm]
    return samples, arms, trace([(arm, [c for c in (r['stamp'], r['start']) if c]) for arm, r in middle])


class Server:
    """A `simee serve` of this run's own, and a connection to it."""

    def __init__(self, simee, work, env, name):
        work = os.path.join(work, 'serve-' + name)
        os.makedirs(work, exist_ok=True)
        self.spans = os.path.join(work, 'spans.jsonl')
        # Short: a Unix socket's path has room for about 100 bytes.
        self.socket_dir = tempfile.mkdtemp(prefix='pf-', dir='/tmp')
        path = os.path.join(self.socket_dir, 's')
        self.log = open(os.path.join(work, 'serve.log'), 'w')
        env = dict(env, SIMEE_CALL_SPANS=self.spans, SIMEE_STATE_DIR=os.path.join(work, 'state'))
        self.process = subprocess.Popen([simee, 'serve', '--socket', path], env=env, stdout=self.log, stderr=self.log)
        # A server before this one may have written there.
        self.at = os.path.getsize(self.spans) if os.path.exists(self.spans) else 0
        for _ in range(200):
            self.peer = socket.socket(socket.AF_UNIX)
            try:
                self.peer.connect(path)
                break
            except OSError:
                self.peer.close()
                if self.process.poll() is not None:
                    raise SystemExit(f'simee serve ended: see {self.log.name}')
                time.sleep(0.05)
        else:
            raise SystemExit('simee serve did not answer')
        self.answers = self.peer.makefile('r')

    def call(self, method, params):
        """The answer, and the call's spans."""
        self.peer.sendall((json.dumps({'id': 1, 'method': method, 'params': params}) + '\n').encode())
        while True:
            answer = json.loads(self.answers.readline())
            if 'result' in answer or 'error' in answer:
                break
        if 'error' in answer:
            raise SystemExit(f'{method}: {answer["error"]}')
        with open(self.spans) as f:
            f.seek(self.at)
            line = json.loads(f.readline())
            self.at = f.tell()
        assert line['method'] == method, line['method']
        return answer['result'], line['spans']

    def stop(self):
        self.peer.close()
        self.process.send_signal(signal.SIGINT)
        try:
            self.process.wait(20)
        except subprocess.TimeoutExpired:
            self.process.kill()
        self.log.close()
        shutil.rmtree(self.socket_dir, ignore_errors=True)


def private_sdk(real, work):
    """An SDK of this run's own: the real one's image, and copies of what host ART installed, with none of its caches."""
    sdk = os.path.join(work, 'sdk')
    art = os.path.join(sdk, 'simee/host-art')
    os.makedirs(art)
    os.symlink(os.path.join(real, 'system-images'), os.path.join(sdk, 'system-images'))
    clone = ['cp', '-c', '-R'] if sys.platform == 'darwin' else ['cp', '-a', '--reflink=auto']
    for name in sorted(os.listdir(os.path.join(real, 'simee/host-art'))):
        if name.startswith(('art-', 'layoutlib-')):
            subprocess.run([*clone, os.path.join(real, 'simee/host-art', name), art], check=True)
    return sdk


def forget(sdk):
    """Empties the caches a first run fills."""
    for name in ('framework', 'host-app', 'boot'):
        shutil.rmtree(os.path.join(sdk, 'simee/host-art', name), ignore_errors=True)


def filled(answer, what):
    """Ends the run at a start that had to go without what simee makes once: it is another case, and takes twice as long."""
    without = [name for name in ('boot_image', 'compiled') if not answer.get(name)]
    if without:
        raise SystemExit(f'{what}: started without {" and ".join(without)} ({answer.get("no_boot_image", "no reason given")})')


def fill(server, template, spec, images, path, work):
    """Fills the caches with starts nobody counts. `install` makes the boot image and the template's code before its run."""
    apk = os.path.join(work, 'fill.apk')
    server.call('prototype_stamp', {'spec': dict(spec, id=f'{spec["id"]}-fill'), 'path': apk, 'overwrite': True, 'template': path, 'assets': images})
    for install in (True, False):
        answer, _ = server.call('host_app', {'apk': apk, 'steps': [], 'timeout_s': 300, 'install': install})
    filled(answer, f'{template}, after its caches were filled')


def measure(args, templates, specs, work, keep):
    module = load('prototype_specs')
    sdk = private_sdk(args.sdk, work)
    env = dict(os.environ, ANDROID_HOME=sdk, ANDROID_SDK_ROOT=sdk, SIMEE_CALL_SPANS_TEXT='\n'.join(module.MARKERS[s] for s in specs))
    images = {s: module.write_images(s, pathlib.Path(work, 'images', s)) for s in specs}
    texts = {s: json.load(open(os.path.join(SPECS, s + '.json'))) for s in specs}
    records = []

    def serve(template):
        # simee compiles the code of the template it stamps from, and of no other.
        return Server(os.path.abspath(args.simee), work, dict(env, SIMEE_PROTOTYPE_TEMPLATE=templates[template]), template)

    def run(server, round_, spec, template, cases, number):
        # Its own id: an agent's next spec is another app, and none of its copies is there.
        own = dict(texts[spec], id=f'{texts[spec]["id"]}-{number}')
        apk = os.path.join(work, 'app.apk')
        _, stamp = server.call('prototype_stamp', {'spec': own, 'path': apk, 'overwrite': True, 'template': templates[template], 'assets': images[spec]})
        for case in cases:
            answer, start = server.call('host_app', {'apk': apk, 'steps': [], 'timeout_s': 300})
            if not answer['ok']:
                raise SystemExit(f'{spec} {template}: {json.dumps(answer)[:3000]}')
            if case != 'cold':
                filled(answer, f'{spec} {template} {case}')
            record = {'round': round_, 'arm': f'{spec} {template} {case}', 'stamp': stamp if case != 'again' else None, 'start': start,
                      'load1': round(os.getloadavg()[0], 2)}
            records.append(record)
            keep.write(json.dumps(record) + '\n')
            keep.flush()
            took = MISSED if missed(start) else f'{ms(analyze(record["stamp"], start)["first_frame"]):.0f} ms'
            print(f'{record["arm"]}: {took}', file=sys.stderr)

    pairs = [(s, t) for s in specs for t in templates]
    number = 0
    for round_ in range(1, args.cold_rounds + 1):
        for spec, template in pairs:
            forget(sdk)
            number += 1
            server = serve(template)
            try:
                run(server, round_, spec, template, ['cold'], number)
            finally:
                server.stop()
    servers = {}
    try:
        for template in templates:
            servers[template] = serve(template)
            fill(servers[template], template, texts[specs[0]], images[specs[0]], templates[template], work)
        for round_ in range(1, args.rounds + 1):
            turn = (round_ - 1) % len(pairs)
            for spec, template in pairs[turn:] + pairs[:turn]:
                number += 1
                run(servers[template], round_, spec, template, ['new', 'again'], number)
    finally:
        for server in servers.values():
            server.stop()
    if args.patch:
        for template in templates:
            # `prototype` takes the template its server was started with.
            server = serve(template)
            try:
                for round_ in range(1, args.rounds + 1):
                    turn = (round_ - 1) % len(specs)
                    for spec in specs[turn:] + specs[:turn]:
                        # A new app each round: one app gets faster with every patch, and its rounds would measure that.
                        own = dict(texts[spec], id=f'{texts[spec]["id"]}-live-{round_}')
                        answer, spans = patch_new_app(server, own, images[spec], CHANGED[spec])
                        record = {'round': round_, 'arm': f'{spec} {template} patch', 'answer': answer, 'patch': spans, 'load1': round(os.getloadavg()[0], 2)}
                        records.append(record)
                        keep.write(json.dumps(record) + '\n')
                        keep.flush()
                        print(f'{record["arm"]} {round_}: {patched(answer, spans)[0][1]:.1f} ms', file=sys.stderr)
            finally:
                server.stop()
    return records


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--simee', default='target/release/simee')
    p.add_argument('--template', action='append', default=[], metavar='NAME=APK')
    p.add_argument('--specs', default='small,chat,network')
    p.add_argument('--rounds', type=int, default=5)
    p.add_argument('--cold-rounds', type=int, default=3)
    p.add_argument('--patch', action='store_true', help='also patches each app while it runs')
    p.add_argument('--quick', action='store_true', help='one round of each, for a check that it works')
    p.add_argument('--sdk', default=os.environ.get('ANDROID_HOME') or os.path.expanduser('~/Library/Android/sdk' if sys.platform == 'darwin' else '~/Android/Sdk'))
    p.add_argument('--out', default='bench-results')
    p.add_argument('--note', default='')
    p.add_argument('--no-quiet-gate', action='store_true')
    p.add_argument('--read', metavar='SPANS')
    args = p.parse_args()
    if args.read:
        with open(args.read) as f:
            samples, arms, _ = report([json.loads(line) for line in f])
        print(table(samples, arms))
        return 0
    if args.quick:
        args.rounds = args.cold_rounds = 1
    templates = dict(t.split('=', 1) for t in args.template)
    if not templates:
        p.error('no --template')
    templates = {name: os.path.abspath(path) for name, path in templates.items()}
    summarize = load('summarize')
    summarize.quiet_gate(args.no_quiet_gate)
    os.makedirs(args.out, exist_ok=True)
    base = os.path.join(args.out, 'prototype-frame-' + time.strftime('%Y%m%d-%H%M%S'))
    before = summarize.host()
    with tempfile.TemporaryDirectory(prefix='prototype-frame-') as work, open(base + '.spans.jsonl', 'w') as keep:
        records = measure(args, templates, args.specs.split(','), os.path.realpath(work), keep)
    samples, arms, traced = report(records)
    arms.sort(key=lambda a: CASES.index(a.split()[-1]))
    with open(base + '.trace.json', 'w') as f:
        json.dump(traced, f)
    starts = [r for r in records if 'start' in r]
    cut = [f'{r["arm"]}, round {r["round"]}, load {r["load1"]}' for r in starts if missed(r['start'])]
    reasons = [f'{len(cut)} of {len(starts)} starts ended before their content was drawn: ' + '; '.join(cut)] if cut else []
    summary = summarize.finish('prototype-frame', samples, before, summarize.host(), base + '.json', ' '.join(sys.argv[1:]), arms, args.note,
                               published=published, reasons=reasons)
    own = [s for s in samples if s['metric'] in published(s['arm'])]
    cases = [(case, [a for a in arms if a.endswith(' ' + case)]) for case in CASES]
    text = [f'## {case}\n\n{table(own, of)}\n' for case, of in cases if of] + summary.split('\n\n', 1)[1].splitlines()
    causes = [f'# {summarize.CAUSES}\n'] + [f'## {case}\n\n{table(samples, of)}\n' for case, of in cases if of] + ['The three largest parts:\n']
    causes += [f'- {arm}: ' + ', '.join(f'{name} {value:.0f} ms' for name, value in largest(samples, arm)) for arm in arms if not arm.endswith(' patch')]
    for path, lines in ((base + '.md', text), (base + '-causes.md', causes)):
        with open(path, 'w') as f:
            f.write('\n'.join(lines) + '\n')
    print('\n'.join([*text, '', f'Every step: {base}-causes.md ({summarize.CAUSES})']))
    return 1 if cut else 0


if __name__ == '__main__':
    sys.exit(main())
