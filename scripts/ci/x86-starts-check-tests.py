#!/usr/bin/env python3
"""Tests of x86-starts-check.py, run by test-x86-soak-check.sh. Every start here is made up after the lines that the app writes."""

import gzip
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
KINDS = ["vv", "ev", "ew", "v", "vv", "ev", "ew", "e", "ee", "ev", "ew", "w"]


def thread(at=1000, **other):
    fields = dict(instance=0, devices=0, counted=0, count=90, filled=0, got=90, swapchain=1, egl=1, egl_error=0, egl_step=6)
    fields |= dict(vulkan_began=at, vulkan_ended=at + 9, egl_began=at + 10, egl_ended=at + 19, vulkan_sum=77, egl_sum=88, egl_length=3000)
    return list((fields | other).values())


def start(n, *threads, how="ok", note="", kind=None, pid=0):
    kind = kind or KINDS[n % 12]
    its = list(threads) or [thread(1000 + i) for i in range(len(kind))]
    return {"boot": 1, "n": n, "how": how, "kind": kind, "gap": 0, "pid": pid or 2000 + n, "threads": [] if how in ("died", "silent") else its, "took": 9, "note": note}


BLANK = dict(count=4, got=4, vulkan_sum=5)
PLANTS = [
    start(900001, thread(got=45, vulkan_sum=5), thread(1001), how="odd", kind="vv"),
    start(900002, thread(swapchain=0, vulkan_sum=5), thread(1001), how="odd", kind="vv"),
    start(900003, thread(egl=0, egl_error=0x3009, egl_step=4, egl_sum=0), thread(1001), how="odd", kind="vv"),
    start(900004, thread(egl_sum=5), thread(1001), how="odd", kind="vv"),
    start(900005, how="died", kind="vv", note="pid=7 reason=5 status=11 crash"),
    start(900006, how="silent", kind="vv", note="pid=8 (start-0) S"),
]


class Starts(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix="x86-starts-check."))
        self.addCleanup(shutil.rmtree, self.dir)

    def boot(self, arm, count, *special, plants=PLANTS, logcat="", log="emu: boot completed in 9.0s\n"):
        """`count` good starts from 0, and the special ones after them."""
        d = self.dir / f"{arm}-{len(list(self.dir.iterdir()))}"
        d.mkdir()
        (d / "run.json").write_text(json.dumps({"kind": "starts", "arm": arm, "image": "36:google_apis_playstore", "emu": "abc", "host_cpu": "A"}))
        every = [*plants, *(start(n) for n in range(count)), *special]
        (d / "starts.jsonl").write_text("".join(json.dumps(s) + "\n" for s in every))
        with gzip.open(d / "boot-1.logcat.gz", "wt") as f:
            f.write(logcat)
        (d / "boot-1.log").write_text(log)

    def check(self, *options):
        done = subprocess.run([sys.executable, "-I", HERE / "x86-starts-check.py", *options, *sorted(self.dir.iterdir())], capture_output=True, text=True)
        self.assertNotIn("Traceback", done.stderr)
        return done.returncode, done.stdout

    def test_nothing_in_enough(self):
        self.boot("soft", 26_800)
        self.boot("kvm", 26_800)
        code, out = self.check()
        self.assertEqual(code, 0, out)
        self.assertIn("**ABSENT.**", out)
        self.assertIn("| soft | 1 | 20,100 | 0 | 0 | 0 | 0 | 6,700 | 0 | 0 | 0 | 0 | 0 |", out)

    def test_nothing_in_too_few(self):
        self.boot("soft", 800)
        self.boot("kvm", 26_800)
        code, out = self.check()
        self.assertEqual(code, 3, out)
        self.assertIn("**OPEN.**", out)

    def test_one_on_kvm_is_the_guests(self):
        self.boot("soft", 800, start(801, thread(), thread(1001, **BLANK, swapchain=0)))
        self.boot("kvm", 800, start(801, thread(), thread(1001, **BLANK)))
        code, out = self.check()
        self.assertEqual(code, 3, out)
        self.assertIn("**RACE.** LIST: KVM", out)
        self.assertIn("**OPEN.** EGL: nobody", out)
        self.assertIn("soft, the signs by kind and thread: ev, second 1×", out)
        self.assertIn("two threads: no VK_KHR_swapchain 1×", out)
        self.assertIn("two threads: a short list of extensions 1×", out)

    def test_only_ours_needs_enough_kvm(self):
        self.boot("soft", 800, *(start(804 + 12 * i, thread(egl=0, egl_step=2, egl_error=0x3001, egl_sum=0), thread(1001)) for i in range(3)))
        self.boot("kvm", 800)
        code, out = self.check()
        self.assertEqual(code, 3, out)
        # 603 of the translator's: (603 / (603 + n)) ** 3 < 1%.
        self.assertIn("KVM needs 2,196.", out)
        self.boot("kvm", 2_200)
        code, out = self.check()
        self.assertEqual(code, 1, out)
        self.assertIn("**OURS.** EGL: only", out)
        self.assertIn("eglInitialize failed (0x3001) 3×", out)

    def test_one_thread_refutes_the_race(self):
        self.boot("soft", 800, start(807, thread(swapchain=0)))
        self.boot("kvm", 800)
        self.assertIn("Control on soft: one thread sees it too (1 of 201)", self.check()[1])

    def test_incomplete_and_first(self):
        self.boot("soft", 8, start(12, thread(filled=5, **BLANK, swapchain=0), thread(1001)))
        out = self.check()[1]
        self.assertIn("VK_INCOMPLETE 1×", out)
        self.assertIn("vv, first 1×", out)

    def test_a_death_after_a_failed_start(self):
        died = "pid=9 reason=5 status=11 crash"
        words = "12-26 14:48:10.533  2801  2805 W libEGL  : eglInitialize(0x79c7) failed (EGL_NOT_INITIALIZED)\n"
        hwui = "12-26 11:41:22.657  2806  2814 F HWUI    : Assertion failed: !hasKHRSwapchainExtension\n"
        self.boot("soft", 800, start(801, how="died", note=died), start(804, how="died", note=died), start(806, how="died", note=died), logcat=words + hwui)
        self.boot("kvm", 800)
        out = self.check()[1]
        self.assertIn("it died after a failed start of EGL 1×", out)
        self.assertIn("it died after HWUI had no swapchain 1×", out)
        self.assertIn("of 2 with a short list, eglInitialize failed in 0 and 2 crashed for it", out)
        self.assertIn("it died: a native crash 1×", out)
        self.assertIn("| soft | 1 | 603 | 2 | 0 | 2 | 1 | 200 |", out)

    def test_angle_with_less(self):
        self.boot("soft", 800, start(801, thread(egl_sum=5, egl_length=2900), thread(1001, egl_sum=5, egl_length=2900)))
        self.boot("kvm", 800)
        self.assertIn("two threads: ANGLE offers fewer extensions 1×", self.check()[1])

    def test_one_ended_for_memory_doesnt_count(self):
        self.boot("soft", 8, start(10, how="died", note="pid=9 reason=3 status=0 lmk"))
        self.assertIn("| soft | 1 | 6 | 0 | 0 | 0 | 0 | 2 | 0 | 0 | 0 | 0 | 1 |", self.check()[1])

    def test_a_wrong_first_one_makes_no_other_wrong(self):
        self.boot("soft", 40, start(41, thread(egl_sum=1), thread(1001)))
        self.assertIn("| soft | 1 | 31 | 0 | 0 | 0 | 1 | 10 | 0 | 0 | 0 | 0 | 0 |", self.check()[1])

    def test_a_boot_that_misses_what_was_planted(self):
        self.boot("soft", 800, plants=PLANTS[:1] + PLANTS[2:])
        code, out = self.check()
        self.assertEqual(code, 3, out)
        self.assertIn("doesn't count (800 starts): not found of what went wrong on purpose: no VK_KHR_swapchain", out)
        self.assertEqual(self.check("--count")[1].split(), ["0", "0"])

    def test_a_difference(self):
        self.boot("check@3", 8, log="thread 'vcpu0' panicked at crates/emu-x86soft/src/check.rs:9:9:\n")
        code, out = self.check()
        self.assertEqual(code, 1, out)
        self.assertIn("**DIFFERENCE.**", out)

    def test_count(self):
        self.boot("soft", 800, start(801, thread(egl=0, egl_step=2), thread(1001)), start(802, thread(swapchain=0), thread(1001)))
        self.assertEqual(self.check("--count")[1].split(), ["602", "1"])


if __name__ == "__main__":
    unittest.main()
