"""Tests of scripts/automobile-direct.py's rows and verdicts; scripts/test-automobile-direct.sh runs them."""

import json
import os
import re
import struct
import sys
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True

import android  # noqa: E402
import core  # noqa: E402
import ios  # noqa: E402


def listed(script):
    """The distinct tool lines of an AutoMobile harness script, in order, as a phone gets them."""
    with open(os.path.join(os.path.dirname(HERE), script), encoding="utf-8") as f:
        text = f.read()
    block = re.search(r"^tools=\(\n(.*?)^\)$", text, re.M | re.S).group(1)
    # The variables a line uses, from the script's own `name=value` line for them.
    block = re.sub(r"\$(\w+)", lambda v: re.search(rf"^(?:\w+=\S+ )*{v[1]}=(\S+)", text, re.M)[1], block)
    lines = [line.strip() for line in block.splitlines() if line.strip().startswith('"')]
    return list(dict.fromkeys(line[1:-1].replace('\\"', '"') for line in lines))


class Direct(unittest.TestCase):
    def test_every_call_of_each_harness_is_a_row(self):
        for script, platform in [("automobile-harness-android.sh", android), ("automobile-harness.sh", ios)]:
            rows = [r.tool for r in platform.rows.all]
            self.assertEqual(sorted(rows), sorted(listed(script)), script)
            self.assertEqual(len(rows), len(set(rows)), script)

    def verdict(self, check, calls=()):
        with tempfile.TemporaryDirectory() as d:
            log = os.path.join(d, "gate.jsonl")

            def row(_):
                with open(log, "a", encoding="utf-8") as f:
                    f.writelines(json.dumps(c) + "\n" for c in calls)
                return check()

            return core.run_row(core.Row("tool", "method", row), None, log)[:2]

    def test_only_a_call_that_is_read_back_without_a_stock_tool_passes(self):
        def says(error):
            def check():
                raise error

            return check

        adb = {"tool": "adb", "argv": ["-s", "emulator-5554", "shell", "id"]}
        runtimes = {"tool": "xcrun", "argv": ["simctl", "runtime", "match", "list", "-j"]}
        self.assertEqual(self.verdict(lambda: None), (core.PASS, ""))
        self.assertEqual(self.verdict(says(core.Fail("no"))), (core.FAIL, "no"))
        self.assertEqual(self.verdict(says(KeyError("k")))[0], core.FAIL)
        self.assertEqual(self.verdict(says(core.NotRead("unseen"))), (core.NOT_READ, "unseen"))
        self.assertEqual(self.verdict(says(core.NoMethod("none"))), (core.NO_METHOD, "none"))
        self.assertEqual(self.verdict(lambda: None, [adb]), (core.FAIL, "simee ran adb shell id"))
        self.assertEqual(self.verdict(says(core.NotRead("unseen")), [adb])[0], core.FAIL)
        # The server's own listing of the installed runtimes is not a row's call; a device's is.
        self.assertEqual(self.verdict(lambda: None, [runtimes]), (core.PASS, ""))
        self.assertEqual(self.verdict(lambda: None, [{"tool": "xcrun", "argv": ["simctl", "list"]}])[0], core.FAIL)

    def test_a_picture_moved_by_what_most_rows_say(self):
        rows = [bytes([i, i // 256]) for i in range(200)]
        self.assertEqual(core.shift(rows, rows[30:] + [b"new%d" % i for i in range(30)]), 30)
        self.assertEqual(core.shift(rows, rows), 0)

    def test_words_moved_by_what_both_screens_show(self):
        before = [("Settings", 0, 400, 1), ("General", 0, 1200, 1), ("Camera", 0, 1800, 1), (">", 0, 1200, 1)]
        after = [("General", 0, 800, 1), ("Camera", 0, 1400, 1), (">", 0, 500, 1), ("Apps", 0, 2000, 1)]
        self.assertEqual(ios.moved(before, after), 400)
        self.assertEqual(ios.moved(before, [("Apps", 0, 2000, 1)]), 0)

    def test_a_bitmap_reads_the_same_at_24_and_32_bits(self):
        def bmp(depth):
            pixel = b"\x01\x02\x03" + b"\xff" * (depth // 8 - 3)
            line = (pixel * 3).ljust((3 * depth // 8 + 3) // 4 * 4, b"\0")
            return struct.pack("<2sIHHIIiiHH", b"BM", 0, 0, 0, 54, 40, 3, 2, 1, depth) + b"\0" * 24 + line * 2

        with tempfile.TemporaryDirectory() as d:
            read = []
            for depth in (24, 32):
                path = os.path.join(d, f"{depth}.bmp")
                with open(path, "wb") as f:
                    f.write(bmp(depth))
                read.append(ios.bitmap(path))
        self.assertEqual(read[0], read[1])


if __name__ == "__main__":
    unittest.main()
