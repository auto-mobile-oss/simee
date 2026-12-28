#!/usr/bin/env python3
"""Tests for prototype-frame.py's arithmetic over made-up spans: no simee, no runtime.

    python3 -I scripts/bench/test-prototype-frame.py
"""
import importlib.util
import json
import os
import unittest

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


if __name__ == '__main__':
    unittest.main()
