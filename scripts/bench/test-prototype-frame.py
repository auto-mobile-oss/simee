#!/usr/bin/env python3
"""Tests for prototype-frame.py's arithmetic over made-up spans: no simee, no runtime.

    python3 -I scripts/bench/test-prototype-frame.py
"""
import contextlib
import importlib.util
import io
import json
import os
import tempfile
import unittest
import unittest.mock

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location('prototype_frame', os.path.join(HERE, 'prototype-frame.py'))
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)

MS = 1_000_000


def span(name, start, end, process='', **more):
    return {'name': name, 'start_ns': start * MS, 'end_ns': end * MS, 'cpu_ns': 0, 'thread': 0, 'process': process, **more}


STAMP = [span('request', 0, 50), span('parse', 0, 2), span('call', 2, 49), span('validate.contract', 3, 13), span('stamp.sign', 20, 45)]


def app(name, start, end, cpu=1, **more):
    return span(name, start, end, 'app', process_cpu_ns=cpu * MS, **more)


START = [
    span('request', 100, 1000), span('call', 100, 1000), span('start.sandbox', 110, 160), span('process', 160, 990), span('spawn', 160, 170),
    app('runner', 200, 300, 90), app('bind_application', 300, 400, 150), app('settle', 400, 900, 500),
    app('pump', 400, 600, cpu_ns=190 * MS), span('Recomposer:recompose', 450, 500, 'app'), span('ignored section', 460, 470, 'app'),
    span('Recomposer:recompose', 410, 590, 'app', thread=3),
    app('draw', 600, 620), app('look', 620, 650), app('pump', 650, 700, cpu_ns=MS), app('draw', 700, 720), app('look', 720, 750), app('pixels', 750, 800),
    app('pump', 800, 900),
]


class Filled(unittest.TestCase):
    def test_a_start_with_all_that_is_made_once_goes_on(self):
        bench.filled({'boot_image': True, 'compiled': True}, 'small r8 new')

    def test_one_without_ends_the_run_and_says_what_it_lacked(self):
        with self.assertRaisesRegex(SystemExit, 'small r8 new: started without boot_image and compiled .none is made yet'):
            bench.filled({'boot_image': False, 'compiled': False, 'no_boot_image': 'none is made yet'}, 'small r8 new')
        with self.assertRaisesRegex(SystemExit, 'without compiled'):
            bench.filled({'boot_image': True}, 'small r8 again')


class Partition(unittest.TestCase):
    def test_the_innermost_span_with_a_part_has_the_time(self):
        got = bench.partition([span('stamp.sign', 0, 10), span('unknown', 2, 6), span('stamp.key', 3, 4)], 0, 12 * MS)
        self.assertEqual(got, {bench.HOST['stamp.sign']: 9 * MS, bench.HOST['stamp.key']: MS, bench.REST: 2 * MS})

    def test_a_span_over_an_edge_counts_inside_it(self):
        self.assertEqual(bench.partition([span('spawn', 0, 10)], 4 * MS, 6 * MS), {bench.HOST['spawn']: 2 * MS})


class Patch(unittest.TestCase):
    def test_its_frames_count_from_the_requests_arrival(self):
        spans = [span('request', 10, 200), span('patch.check', 12, 15), span('patch.app', 16, 18), span('patch.app', 20, 50)]
        answer = {'screen': {'drawn': True, 'first_frame_ms': 7.5, 'last_frame_ms': 90}}
        got = dict(bench.patched(answer, spans))
        self.assertEqual((got['first frame with the change'], got['last frame with the change']), (17.5, 100))
        self.assertEqual((got['simee: patch checked'], got['app: answer'], got['whole call, the screen at rest']), (3, 30, 190))
        with self.assertRaises(SystemExit):
            bench.patched({'screen': None}, spans)

    def test_a_change_is_to_what_is_there(self):
        self.assertEqual(bench.change({'data': {'a': [{'b': 'Hello'}]}}, '/data/a/0/b', 4),
                         ([{'op': 'replace', 'path': '/data/a/0/b', 'value': 'Hello 4'}], 'Hello 4'))
        self.assertEqual(bench.change({'state': {'minutes': 3}}, '/state/minutes', 1)[1], '21')

    def test_a_new_app_finishes_starting_before_its_first_patch(self):
        did, texts = [], ['Hi 1', 'Hi 2', 'Hi 3']

        class Server:
            def call(self, method, params):
                did.append((params['action'], params.get('base_revision')))
                return {'revision': len(did), 'screen': {'texts': texts[:len(did) - 2]}}, [len(did)]

        pause = lambda s: did.append(('pause', s))
        _, spans = bench.patch_new_app(Server(), {'id': 'a', 'state': {'t': 'Hi'}}, [], '/state/t', pause)
        self.assertEqual(did, [('show', None), ('pause', bench.STARTED_S), ('patch', 1), ('patch', 3), ('patch', 4)])
        self.assertEqual(spans, [5])
        self.assertGreater(bench.STARTED_S, 0.6)
        did, texts = [], ['Hi']
        with self.assertRaises(SystemExit):
            bench.patch_new_app(Server(), {'id': 'a', 'state': {'t': 'Hi'}}, [], '/state/t', pause)

    def test_every_spec_has_what_its_patch_changes(self):
        for name, where in bench.CHANGED.items():
            with open(os.path.join(bench.SPECS, name + '.json')) as f:
                bench.change(json.load(f), where, 1)

    def test_a_patch_has_a_column_of_its_own(self):
        spans = [span('request', 0, 200), span('patch.check', 1, 2), span('patch.app', 3, 50)]
        answer = {'screen': {'drawn': True, 'first_frame_ms': 7, 'last_frame_ms': 9}}
        samples, arms, _ = bench.report([{'round': 1, 'arm': 's r patch', 'answer': answer, 'patch': spans}])
        self.assertEqual((arms, samples[0]['arm'], samples[0]['value']), (['s r patch'], 's r patch', 10))
        other = {'round': 1, 'arm': 's r new', 'metric': 'render', 'value': 1}
        self.assertNotIn('render', bench.table([*samples, other], arms), 'no row for what this case has nothing of')


class Analyze(unittest.TestCase):
    def test_the_parts_add_up_to_the_first_frame(self):
        for stamp in (STAMP, None):
            run = bench.analyze(stamp, START)
            self.assertEqual(sum(run['parts'].values()), run['first_frame'])
            # From the request to the end of the pixels, less the two looks, and the stamp before it.
            self.assertEqual(run['first_frame'], (700 - 60 + (50 if stamp else 0)) * MS)

    def test_each_moment_goes_where_it_belongs(self):
        parts = bench.analyze(STAMP, START)['parts']
        self.assertEqual(parts[bench.BOOT], 30 * MS)
        self.assertEqual(parts[('validate', 'contract and limits')], 10 * MS)
        self.assertEqual(parts[('render', 'composition')], 50 * MS, 'the main thread alone, and what is inside a known section')
        self.assertEqual(parts[('load', 'main loop, other work')], 150 * MS)
        self.assertEqual(parts[bench.WAIT], 50 * MS, 'a turn that hardly ran')
        self.assertEqual(parts[('render', 'pixels')], 50 * MS)
        # The stamp's edges, and the start's before the sandbox.
        self.assertEqual(parts[bench.REST], (50 - 2 - 10 - 25 + 10) * MS)

    def test_a_first_runs_other_processes_are_part_of_what_started_them(self):
        parts = bench.analyze(None, [START[0], span('start.stubs', 102, 108), span('spawn', 103, 104), *START[1:]])['parts']
        self.assertEqual(parts[bench.BOOT], 30 * MS, 'from the start of the app')
        self.assertEqual(parts[bench.HOST['start.stubs']], 5 * MS)
        self.assertEqual(parts[bench.HOST['spawn']], 11 * MS)

    def test_settling_leaves_out_the_looks_and_the_process_counts_whole(self):
        run = bench.analyze(None, START)
        self.assertEqual(run['settled'], (800 - 60) * MS)
        self.assertEqual(run['process_cpu'], (90 + 150 + 500) * MS, 'the outermost spans only')

    def test_a_run_whose_content_never_came_says_so(self):
        with self.assertRaisesRegex(ValueError, 'no frame'):
            bench.analyze(None, [s for s in START if s['name'] != 'pixels'])


class Report(unittest.TestCase):
    def records(self):
        return [{'round': r, 'arm': 'small r8 new', 'stamp': STAMP, 'start': START} for r in (1, 2, 3)]

    def test_a_start_that_was_cut_short_is_told_and_not_timed(self):
        records = self.records()
        records[1] = dict(records[1], start=[s for s in START if s['name'] != 'pixels'])
        samples, arms, traced = bench.report(records)
        frames = [s['value'] for s in samples if s['metric'] == 'first frame']
        self.assertEqual((arms, frames.count(bench.MISSED), len(frames)), (['small r8 new'], 1, 3))
        self.assertNotIn(bench.MISSED, bench.table(samples, arms))
        self.assertTrue(bench.largest(samples, arms[0]) and traced)

    def test_a_table_of_every_part(self):
        samples, arms, trace = bench.report(self.records())
        self.assertEqual(arms, ['small r8 new'])
        table = bench.table(samples, arms)
        self.assertIn('| **first frame** | 690.0 (690.0) |', table)
        self.assertIn('| render: composition | 50.0 (50.0) |', table)
        self.assertLess(table.index('**validate**'), table.index('**render**'))
        phases = sum(s['value'] for s in samples if s['round'] == 1 and s['metric'] in [*bench.PHASES, bench.REST[1]])
        self.assertAlmostEqual(phases, 690, places=2)
        self.assertEqual({e['pid'] for e in trace['traceEvents']}, {1, 2}, 'one run of the three, two processes')

    def test_the_largest_parts_come_first(self):
        samples, _, _ = bench.report(self.records())
        self.assertEqual([name for name, _ in bench.largest(samples, 'small r8 new', 2)],
                         ['load: main loop, other work', 'load: framework natives and fonts'])


class Published(unittest.TestCase):
    """What is judged, over made-up samples through the record every benchmark shares."""

    def finish(self, change=lambda s: s, reasons=(), commit='abc', gate='passed'):
        summarize = bench.load('summarize')
        records = [{'round': r, 'arm': 'small r8 new', 'stamp': STAMP, 'start': START, 'load1': 1} for r in (1, 2, 3)]
        samples = change(bench.report(records)[0])
        host = {'simee_commit': commit}
        with tempfile.TemporaryDirectory() as d, unittest.mock.patch.dict(os.environ, BENCH_GATE_STATUS=gate):
            out = os.path.join(d, 'r.json')
            summarize.finish('t', samples, host, host, out, published=bench.published, reasons=reasons)
            said = io.StringIO()
            with contextlib.redirect_stdout(said):
                status = summarize.check([out])
            with open(out) as f, open(os.path.join(d, 'r-causes.json')) as g:
                return json.load(f), json.load(g), status, said.getvalue()

    def test_the_list_is_the_one_that_was_agreed(self):
        self.assertEqual({case: len(names) for case, names in bench.PUBLISHED.items()}, {'cold': 7, 'new': 7, 'again': 6, 'patch': 5})
        self.assertNotIn('validate', bench.published('chat r8 again'))

    def test_a_noisy_step_is_left_out_and_a_noisy_listed_value_blocks(self):
        def noisy(name):
            return lambda samples: [dict(s, value=10 ** s['round']) if s['metric'] == name else s for s in samples]
        result, causes, status, said = self.finish(noisy('look (not counted)'))
        self.assertEqual((status, result['record']['judged']), (0, 7), said)
        self.assertIn('7 values judged, ', said)
        self.assertEqual({s['metric'] for s in result['samples']}, set(bench.PUBLISHED['new']))
        self.assertIn('look (not counted)', {s['metric'] for s in causes['samples']})
        self.assertFalse({s['metric'] for s in causes['samples']} & set(bench.PUBLISHED['new']))
        self.assertIn('never published', causes['never_published'])
        _, _, status, said = self.finish(noisy('first frame'))
        self.assertEqual(status, 1)
        self.assertIn('noisy: first frame', said)

    def test_a_listed_value_that_is_missing_a_cut_start_and_an_uncommitted_list_block(self):
        self.assertIn('settled (small r8 new) was not measured', self.finish(lambda s: [x for x in s if x['metric'] != 'settled'])[3])
        self.assertIn('NOT publishable', self.finish(reasons=['1 of 3 starts ended early'])[3])
        self.assertIn('uncommitted changes', self.finish(commit='abc-dirty')[3])
        self.assertEqual(self.finish(gate='')[2], 1)


if __name__ == '__main__':
    unittest.main()
