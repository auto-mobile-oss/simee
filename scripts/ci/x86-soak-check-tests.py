#!/usr/bin/env python3
"""Tests of x86-soak-check.py, run by test-x86-soak-check.sh.

What `real()` reads is cut from logs of this repository's own runs (testdata/x86-soak/provenance.jsonc). What stands here
under the name MADE_UP is written after the format of such logs, for failures that no kept log has.
"""

import gzip
import importlib.util
import json
import shutil
import struct
import subprocess
import sys
import tempfile
import unittest
import zlib
from pathlib import Path

HERE = Path(__file__).resolve().parent
START = """\
12-25 05:00:00.000     0     0 I         : Linux version 6.6.66
12-25 05:00:09.000   600   600 I SystemServer: Entered the Android system server!
"""

MADE_UP_JAVA = """\
12-25 05:01:00.000  2000  2000 E AndroidRuntime: FATAL EXCEPTION: main
12-25 05:01:00.000  2000  2000 E AndroidRuntime: Process: com.android.settings, PID: 2000
12-25 05:01:00.000  2000  2000 E AndroidRuntime: java.lang.IllegalStateException: row 17 of 20
12-25 05:01:00.000  2000  2000 E AndroidRuntime: \tat com.android.settings.Rows.at(Rows.java:12)
12-25 05:01:00.000  2000  2000 E AndroidRuntime: \tat android.os.Handler.dispatchMessage(Handler.java:99)
"""
MADE_UP_WATCHDOG = """\
12-25 05:03:00.000   600   620 W Watchdog: *** WATCHDOG KILLING SYSTEM PROCESS: Blocked in handler on foreground thread (android.fg)
12-25 05:03:01.000     0     0 I init    : Service 'zygote' (pid 500) received signal 9
12-25 05:03:09.000   900   900 I SystemServer: Entered the Android system server!
"""
MADE_UP_DROPBOX = """\
Drop box contents: 4 entries
Max entries: 1000

========================================
2026-12-25 05:00:01 SYSTEM_BOOT (text, 20 bytes)
isPrevious: false

========================================
2026-12-25 05:01:02 system_app_crash (text, 300 bytes)
Process: com.android.settings
PID: 2000
Flags: 0x3ac8be45
Package: com.android.settings v36 (16)

java.lang.IllegalStateException: row 17 of 20
\tat com.android.settings.Rows.at(Rows.java:12)

========================================
2026-12-25 05:02:00 data_app_anr (text, 300 bytes)
Process: dev.simee.soak
PID: 2100
Subject: Input dispatching timed out (5001ms)

========================================
2026-12-25 05:03:00 system_server_watchdog (text, 300 bytes)
Process: system_server
PID: 600
Subject: Blocked in handler on foreground thread (android.fg)
"""
MADE_UP_ANR_FILE = """\
Subject: Input dispatching timed out (5001ms)
----- pid 2100 at 2026-12-25 05:01:58.123456789+0000 -----
Cmd line: dev.simee.soak
"""
MADE_UP_OOPS = """\
[   60.100000] BUG: unable to handle page fault for address: ffffb0a1c0de0000
[   60.100001] #PF: supervisor read access in kernel mode
[   60.100002] Oops: 0000 [#1] PREEMPT SMP NOPTI
[   60.100003] RIP: 0010:virtqueue_get_buf_ctx+0x5a/0x1b0
[   60.200000] Kernel panic - not syncing: Fatal exception
"""
MADE_UP_WARNING = "[   61.000000] WARNING: CPU: 0 PID: 77 at kernel/time/timer.c:1700 run_timer_softirq+0x2a/0x90\n"
MADE_UP_HUNG = "[  300.000000] INFO: task kworker/0:1:12 blocked for more than 120 seconds.\n"
MADE_UP_TRAP = "[   62.000000] traps: toybox[1234] trap invalid opcode ip:7f12 sp:7ffd error:0 in toybox[5000+1000]\n"
MADE_UP_GUEST_FAULT = "emu: guest fault: vCPU 0: triple fault at 0xffffffff81000000\n"
MADE_UP_PANIC = "thread 'virtio-net' panicked at crates/emu-vmm/src/virtio/net.rs:120:9:\n"


def real(name):
    return (HERE / "testdata/x86-soak" / name).read_text()


class Case(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix="x86-soak-check."))
        self.addCleanup(shutil.rmtree, self.dir)

    def check(self, what, *paths, runs=None):
        args = ["--runs", json.dumps(runs)] if runs is not None else []
        cmd = [sys.executable, "-I", HERE / "x86-soak-check.py", what, *args, *(paths or sorted(self.dir.iterdir()))]
        done = subprocess.run(cmd, capture_output=True, text=True)
        self.assertNotIn("Traceback", done.stderr)
        return done.returncode, done.stdout

    def row(self, out, start):
        rows = [line for line in out.splitlines() if line.startswith(f"| {start}")]
        self.assertEqual(len(rows), 1, f"{start}:\n{out}")
        return rows[0]


class Soak(Case):
    def shard(self, arm="soft", n=1, log="", logcat="", events=(), files=(), samples=61, step=60, grow=lambda i: (300, 60, 200), **run):
        """A shard in which all is well, but for what is given."""
        d = self.dir / f"logs-{arm.replace('@', '-')}-{n}"
        d.mkdir()
        steps = [("boot", True), ("launch", True), ("webview", True), ("stop", True)]
        steps = [{"t": i, "boot": 1, "round": 1, "what": w, "ok": ok, "took": 2.5, "note": ""} for i, (w, ok) in enumerate(steps)]
        steps += [{"t": 9, "boot": 1, "round": 1, "ok": False, "took": 1, "note": "", **e} for e in events]
        (d / "events.jsonl").write_text("".join(json.dumps(e) + "\n" for e in steps))
        rows = ["t\tboot\tround\tram_mib\tother_mib\tthreads\tfiles\tcpu_s\tcode_mib"]
        rows += ["\t".join(map(str, (i * step, 1, 1, 2000, *(*grow(i), 0)[:3], i, *(*grow(i), 0)[3:4]))) for i in range(samples)]
        (d / "samples.tsv").write_text("\n".join(rows) + "\n")
        (d / "boot-1.log").write_text("emu: boot completed in 9.0s\n" + log)
        (d / "boot-1.logcat").write_text(logcat or START)
        for name, text in dict(files).items():
            (d / name).parent.mkdir(exist_ok=True)
            (d / name).write_text(text)
        whole = {"kind": "soak", "arm": arm, "image": "36:default", "cores": 1, "shard": n, "asked": {"minutes": 20}, "host_cpu": "A | B"}
        whole |= {"timeouts": 10, "emu": "abc", "began": 1000, "ended": 2210, "rounds": 4, "boots": 1, **run}
        (d / "run.json").write_text(json.dumps(whole))
        return d

    def fails(self, rule, says="", **soft):
        """The rule fails with it on the translator, and passes without it."""
        self.shard("kvm")
        self.shard("soft", **soft)
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("**FAIL**", self.row(out, f"**{rule}**"))
        listed = [line for line in out.splitlines() if line.startswith(f"| **FAIL** | {rule} | soft |")]
        self.assertEqual(len(listed), 1, out)
        self.assertIn(says, listed[0])
        self.assertTrue(listed[0].endswith("| no |") or rule == "complete", listed[0])
        others = [line for line in out.splitlines() if line.startswith("| **") and "**FAIL**" in line]
        self.assertEqual({line.split("**")[1] for line in others} - {"FAIL"}, {rule}, "no other rule fails")
        return out

    def test_signs_of_the_two_crashes_are_counted_by_arm(self):
        surface = "01-01 00:18:00.000   700   720 E chromium: [ERROR:gl_surface_egl.cc(1055)] eglCreatePbufferSurface failed with error EGL_BAD_SURFACE\n"
        surface += "01-01 00:18:30.000   900   920 W libEGL  : eglInitialize(0x79c73227e080) failed (EGL_NOT_INITIALIZED)\n"
        for tag in ("verification.cc:124", "runtime.cc:717"):
            surface += f"01-01 00:19:00.000   800   804 F earchbox:search: {tag}] GC tried to mark invalid reference 0x20002\n"
        self.shard("kvm")
        self.shard("soft", logcat=START + surface)
        _, out = self.check("soak")
        self.assertIn("a WebView surface that failed: soft 1, kvm 0; an EGL that didn't start: soft 1, kvm 0; a collection that met 0x20002: soft 1, kvm 0.", out)

    def test_kills_and_collections_stand_beside_the_crashes(self):
        kill = "01-01 00:18:00.{:03}   216   216 I lowmemorykiller: Kill 'a.b' (1), uid 1, oom_score_adj 915 to free 1kB rss\n"
        freed = "01-01 00:18:00.000   700   720 I a.b: Explicit concurrent mark compact GC freed 3080KB AllocSpace bytes\n"
        self.shard("kvm", logcat=START + "".join(map(kill.format, range(10))) + freed)
        # The third is the second again.
        soft = self.shard("soft", logcat=START + kill.format(1) + kill.format(2) * 2 + freed * 2)
        _, out = self.check("soak")
        self.assertIn("| soft | 0.3 | 2 | 6 | 1 | 3 | 0 | 0.0 |", out)
        self.assertIn("**soft had 20% of the processes ended for memory that KVM had", out)
        (soft / "boot-1.logcat").write_text(START + "".join(map(kill.format, range(5))))
        self.assertNotIn("ended for memory that KVM had", self.check("soak")[1])

    def test_a_crash_on_purpose_that_nothing_kept_fails(self):
        self.fails("complete", "not whole", events=[{"what": "kept", "note": "the tombstone of the crash on purpose: not whole, or not there"}])

    def test_the_deadlock_of_the_driver_fails_since_its_fix(self):
        stacks = real("soft-vulkan-order.txt")
        page = {"what": "frames", "note": "stalled at frame 9 of 30", "asked": 3, "t": 100}
        # Its app doesn't respond a minute later, by the guest's clock, which `began` is on too.
        anr = START + (
            "01-01 00:19:00.000   600   700 E ActivityManager: ANR in dev.simee.soak (dev.simee.soak/.Main)\n"
            "01-01 00:19:00.000   600   700 E ActivityManager: PID: 2935\n"
            "01-01 00:19:00.000   600   700 E ActivityManager: Reason: Input dispatching timed out\n"
        )
        self.shard("kvm")
        hung = self.shard("soft", events=[page], files={"boot-1.stuck-3": stacks}, logcat=anr)
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("2 **FAIL**", self.row(out, "**vulkan-order**"))
        self.assertNotIn("**FAIL**", self.row(out, "**frames**") + self.row(out, "**anr**"))
        self.assertIn("soft 1 of 1 pages", out)
        # What Android writes down of an app that doesn't respond says it too.
        (hung / "boot-1.stuck-3").write_text(real("soft-vulkan-order-anr.txt"))
        self.assertIn("2 **FAIL**", self.row(self.check("soak")[1], "**vulkan-order**"))
        # Either thread alone is another hang, and so is one that nobody looked into.
        one, two = stacks.split('"Chrome_InProcGp"')
        for other in (one, two, ""):
            (hung / "boot-1.stuck-3").write_text(other)
            code, out = self.check("soak")
            self.assertEqual(code, 1, out)
            self.assertIn("**FAIL**", self.row(out, "**frames**"))
            self.assertIn("**FAIL**", self.row(out, "**anr**"))

    def test_pages_that_the_renderer_saved_are_counted_and_compared(self):
        def png(color):
            """Four by four pixels of one color, but for the last."""

            def part(name, data):
                return struct.pack(">I", len(data)) + name + data + struct.pack(">I", zlib.crc32(name + data))

            lines = (b"\0" + bytes(color) * 4) * 3 + b"\0" + bytes(color) * 3 + b"\1\2\3"
            return b"\x89PNG\r\n\x1a\n" + part(b"IHDR", struct.pack(">IIBBBBB", 4, 4, 8, 2, 0, 0, 0)) + part(b"IDAT", zlib.compress(lines)) + part(b"IEND", b"")

        def page(n, early=(), ok=True, shot=True):
            return {"what": "frames", "ok": ok, "asked": n, "t": 100 + n, "early": list(early), "shot": f"boot-1.page-{n}.png" if shot else None}

        self.shard("kvm")
        events = [page(1), page(2), page(3, ["dev.simee.soak"]), page(4, ["system_server"]), page(5, ["RenderThread-492"]), page(6, ok=False, shot=False)]
        d = self.shard("soft+fork1", events=events, files={"boot-1.stuck-6": real("soft-vulkan-order.txt")})
        for n in range(1, 6):
            (d / f"boot-1.page-{n}.png").write_bytes(png((200, 0, 0) if n == 5 else (0, 0, 200)))
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)  # For page 6.
        row = self.row(out[out.index("### How the pages ended") :], "soft+fork1")
        self.assertEqual(row, "| soft+fork1 | 1 | 0 | 0 | 2 | 3 | 1 of 2 the same, the others by up to 93.75% of pixels | 3 of 3 the same | 1 |")

    def test_a_control_that_lost_its_device_excuses_nobody(self):
        lost = [{"what": "shell", "note": "the boot completed, but adb doesn't answer"}]
        self.shard("kvm")
        self.shard("qemu", events=lost)
        soft = self.shard("soft")
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertNotIn("never worked on the control", out)
        shutil.rmtree(soft)
        self.shard("soft", events=lost)
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("**FAIL**", self.row(out, "**answers**"))

    def test_all_is_well(self):
        self.shard("soft")
        self.shard("kvm")
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertNotIn("FAIL", out)
        self.assertNotIn("What went wrong", out)
        self.assertIn("1 of 1, median 2.5 s ok | 1 of 1, median 2.5 s ok", self.row(out, "**boot**"))
        self.assertIn("300 to 300 MiB ok", self.row(out, "**memory**"))

    # Real logs.

    def test_the_known_crash_is_seen_and_not_the_translators(self):
        # Without the other crash of that boot, which has a test of its own.
        logcat = "".join(line for line in real("soft-bootanim.logcat").splitlines(True) if "droid.bluetooth" not in line)
        self.shard("kvm")
        self.shard("soft", logcat=logcat, log=real("soft-bootanim.log"))
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("| 1, the image's own | 0 ok |", self.row(out, "**bootanimation-mutex**"))
        self.assertIn("| seen | bootanimation-mutex | soft | 1 |", out)
        self.assertIn("pthread_mutex_lock called on a destroyed mutex", out)
        self.assertIn("| no; QEMU has, in other runs |", out)

    def test_the_other_crash_of_that_boot_fails(self):
        self.shard("kvm")
        self.shard("soft", logcat=real("soft-bootanim.logcat"), log=real("soft-bootanim.log"))
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("| 1 **FAIL** | 0 ok |", self.row(out, "**native-crash**"))
        self.assertIn("droid.bluetooth", out)

    def test_the_same_abort_in_another_process_isnt_the_known_one(self):
        self.fails("native-crash", "pthread_mutex_lock called on a destroyed mutex", logcat=real("kvm-screencap.logcat"))

    def test_the_same_cause_in_another_process_on_kvm_is_told_but_no_excuse(self):
        self.shard("kvm", logcat=real("kvm-screencap.logcat"))
        self.shard("soft", logcat=real("kvm-screencap.logcat").replace("screencap", "wallpaper"))
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("no, but for the same reason in screencap", out)

    def test_a_service_timeout_the_lost_network_stack_and_what_dies_of_it(self):
        self.shard("kvm")
        self.shard("soft", logcat=real("soft-network-stack.logcat"))
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        for rule in ("service-timeout", "network-stack", "system-server"):
            self.assertIn("| 1 **FAIL** | 0 ok |", self.row(out, f"**{rule}**"))
        for rule in ("anr", "java-crash"):
            self.assertIn("| 0 ok | 0 ok |", self.row(out, f"**{rule}**"), "each is told once, by the rule of its own")
        self.assertIn("com.android.networkstack.tethering/.TetheringService, waited 22233ms; killed for it at 08:42:21: bg anr", out)
        self.assertIn("started again: Lost network stack", out)

    def test_a_service_timeout_that_qemu_has_too(self):
        lines = real("soft-network-stack.logcat").splitlines(True)[:12]
        self.shard("kvm")
        self.shard("qemu", logcat="".join(lines).replace(" 933", " 940").replace("22233", "21000"))
        self.shard("soft", logcat="".join(lines))
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("| **FAIL** | service-timeout | soft | 1 |", out)
        self.assertIn("| qemu x1 |", out)

    def test_bluetooths_controller_is_late(self):
        out = self.fails("bluetooth-hci", "Timed out waiting for SET_EVENT_MASK(0x0c01) for 2000ms", logcat=real("qemu-hci.logcat"))
        self.assertIn("for 5000ms", out)

    def test_the_tsc_is_called_unstable(self):
        self.fails("tsc-unstable", "Marking clocksource 'tsc' as unstable", log=real("soft-tsc.log"))

    def test_the_tsc_went_back_between_two_vcpus(self):
        self.fails("tsc-unstable", "Measured 4 cycles TSC warp between CPUs", log=real("soft-tsc-warp.log"))

    def test_the_drivers_deadlock_on_a_control(self):
        page = {"events": [{"what": "frames", "note": "stalled", "asked": 3}], "files": {"boot-1.stuck-3": real("soft-vulkan-order.txt")}}
        self.shard("soft")
        self.shard("qemu", **page)
        self.assertEqual(self.check("soak")[0], 0)
        self.shard("kvm", **page)
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertEqual(self.row(out, "**vulkan-order**").count("**FAIL**"), 1)

    def test_an_anr_that_only_qemu_has_too_fails_and_is_named(self):
        self.shard("kvm")
        self.shard("qemu", logcat=real("soft-anr.logcat"))
        self.shard("soft", logcat=real("soft-anr.logcat"))
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("**FAIL**", self.row(out, "**anr**"))
        self.assertRegex(out, r"\| \*\*FAIL\*\* \| anr \| soft \|.*\| qemu x\d+ \|")
        shutil.rmtree(self.dir / "logs-kvm-1")
        self.shard("kvm", logcat=real("soft-anr.logcat"))
        self.assertEqual(self.check("soak")[0], 0)

    def test_three_times_the_timeouts_excuse_no_anr(self):
        self.shard("kvm", timeouts=3)
        self.shard("soft", timeouts=3, logcat=real("soft-anr.logcat"))
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("**FAIL**", self.row(out, "**anr**"))
        self.assertIn("any slow guest has ANRs and service timeouts: logs-soft-1.", out)

    def test_timeouts_that_werent_stretched_are_told(self):
        self.shard("kvm")
        self.shard("soft", timeouts=1)
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("any slow guest has ANRs and service timeouts: logs-soft-1.", out)

    def test_a_crash_that_kvm_has_too_is_the_images_own(self):
        self.shard("kvm", logcat=real("kvm-surfaceflinger.logcat"))
        # The same on another day: other pids and addresses.
        self.shard("soft", logcat=real("kvm-surfaceflinger.logcat").replace("507", "1911").replace("543", "1922").replace("12-25", "12-26"))
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("| 2, the image's own | 2 |", self.row(out, "**native-crash**"))
        self.assertIn("| kvm x1 |", out)
        self.assertIn("SIGSEGV in HostConnection::connect(VirtGpuCapset)", out)

    def test_a_crash_on_kvm_alone_fails_nothing(self):
        self.shard("kvm", logcat=real("kvm-surfaceflinger.logcat"))
        self.shard("soft")
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("| seen | native-crash | kvm |", out)

    def test_a_program_that_crashes_again_and_again(self):
        self.shard("kvm")
        self.shard("soft", logcat=real("kvm-ps16k.logcat"))
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("| 3 **FAIL** |", self.row(out, "**native-crash**"))
        self.assertIn("| 1 **FAIL** |", self.row(out, "**system-server**"))
        self.assertIn("started again: surfaceflinger received signal 6", out)

    def test_anr(self):
        self.shard("kvm")
        self.shard("kvm@12", logcat=real("soft-anr.logcat").replace("com.android.phone", "com.example"))
        self.shard("soft", logcat=real("soft-anr.logcat"))
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("| 2 **FAIL** |", self.row(out, "**anr**"))
        self.assertNotIn("| seen | anr | soft |", out, "KVM with a part of a CPU is told, and excuses nothing")
        self.assertIn("ANR in com.android.phone: Process ProcessRecord", out)
        self.assertIn("| kvm@12 x1 |", out)

    def test_an_anr_in_logcat_dropbox_and_a_file_is_one(self):
        # Three of them; a file of the watchdog's half time and a stack trace that was asked for are none.
        files = {"boot-1.dropbox": real("soft-anrs.dropbox"), "anr/1-anr_2026-12-25-08-04-19-242": real("soft-anrs.phone.txt")}
        files |= {"anr/1-anr_2026-12-25-08-02-10-753": real("soft-anrs.pre-watchdog.txt"), "anr/1-trace_00": real("soft-anrs.phone.txt")[-600:]}
        self.shard("kvm")
        self.shard("soft", logcat=real("soft-anrs.logcat"), files=files)
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("| 3 **FAIL** | 0 ok |", self.row(out, "**anr**"))
        self.assertIn("| 0 ok | 0 ok |", self.row(out, "**watchdog**"))
        self.assertIn("stuck for half its watchdog's time 1 times", out)

    def test_the_dropbox_alone_has_the_anrs_whose_logcat_is_overwritten(self):
        self.shard("kvm")
        self.shard("soft", files={"boot-1.dropbox": real("soft-anrs.dropbox")})
        self.assertIn("| 2 **FAIL** | 0 ok |", self.row(self.check("soak")[1], "**anr**"))

    def test_the_crashes_made_on_purpose_are_found_and_no_failures(self):
        planted = real("kvm-play-planted.logcat")
        self.shard("kvm", planted=True, logcat=planted)
        self.shard("soft", planted=True, logcat=planted)
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertNotIn("What went wrong", out)

    def test_a_second_crash_like_one_made_on_purpose_is_a_failure(self):
        planted = real("kvm-play-planted.logcat")
        again = planted.replace("12-25 16:15:", "12-25 16:45:").replace(" 4009 ", " 5009 ").replace("pid: 4009, tid: 4009", "pid: 5009, tid: 5009").replace(" 3316 ", " 4316 ").replace("pid 4009", "pid 5009").replace("PID: 3316", "PID: 4316")
        self.shard("kvm", planted=True, logcat=planted)
        self.shard("soft", planted=True, logcat=planted + again)
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("**FAIL**", self.row(out, "**native-crash**"))
        self.assertIn("**FAIL**", self.row(out, "**java-crash**"))

    def test_logs_that_dont_show_the_crashes_made_on_purpose(self):
        self.shard("kvm")
        self.shard("soft", planted=True)
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("the native-crash made on purpose is in no log", out)

    def test_a_reboot_that_was_asked_for(self):
        self.shard("kvm")
        self.shard("soft", logcat=real("kvm-reboot.logcat"), log=real("kvm-reboot.log"), events=[{"what": "reboot", "ok": True}])
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)

    # A release image has no kernel lines in logcat.
    RELEASE = """\
12-25 05:00:01.000   238   238 I vold    : Vold 3.0 (the awakening) firing up
12-25 05:00:09.000   600   600 I SystemServer: Entered the Android system server!
"""

    def test_a_reboot_of_a_release_image_is_no_restart_of_system_server(self):
        again = self.RELEASE.replace("05:00", "05:07").replace("   600   600", "   655   655")
        self.shard("kvm")
        self.shard("soft", logcat=self.RELEASE + again)
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertNotIn("overwritten", out)

    def test_a_restart_of_system_server_on_a_release_image(self):
        again = "12-25 05:07:09.000   900   900 I SystemServer: Entered the Android system server!\n"
        self.fails("system-server", "started again: no reason found", logcat=self.RELEASE + again)

    def test_a_logcat_that_begins_again_repeats_itself(self):
        self.shard("kvm")
        self.shard("soft", logcat=self.RELEASE + self.RELEASE.splitlines(True)[1])
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)

    def test_the_table_says_whose_play_store_was_off(self):
        image = "36:google_apis_playstore"
        update = "12-25 05:02:00.000   600   690 I ActivityManager: Force stopping com.google.android.gms appid=10148 user=-1: installPackageLI\n"
        own = update.replace("com.google.android.gms", "dev.simee.soak").replace("05:02", "05:03")
        self.shard("kvm", image=image, logcat=START + update + own)
        self.shard("soft", image=image, store="off")
        self.shard("soft", n=2, image=image, store="came back on")
        out = self.check("soak")[1]
        self.assertIn("| on, as shipped; 1 updates |", self.row(out, "logs-kvm-1"))
        self.assertIn("| off |", self.row(out, "logs-soft-1"))
        self.assertIn("| came back on |", self.row(out, "logs-soft-2"))

    def test_a_play_store_that_stays_on_fails(self):
        self.fails("complete", "stretched 3 times, not 10", events=[{"what": "stretch", "note": "Android's timeouts are stretched 3 times, not 10"}])
        for d in self.dir.iterdir():
            shutil.rmtree(d)
        self.fails("complete", "it can't be turned off", events=[{"what": "store", "note": "it can't be turned off: SecurityException"}])

    def test_a_reboot_that_was_not(self):
        self.fails("guest-reset", "reset 1 times, and was asked to 0", logcat=real("kvm-reboot.logcat"), log=real("kvm-reboot.log"))

    def test_kernel_stall(self):
        self.fails("kernel-warning", "rcu_preempt self-detected stall on CPU", log=real("kvm-stall.log"))

    def test_kernel_lockup(self):
        self.fails("kernel-warning", "BUG: workqueue lockup", log=real("kvm-lockup.log"))

    def test_notices_of_a_healthy_kernel_are_no_failure(self):
        self.assertIn("WARNING: ", real("kvm-notices.log"))
        self.shard("kvm")
        self.shard("soft", log=real("kvm-notices.log"))
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)

    # Lines that are made up.

    def test_made_up_java_crash_counts_once_in_logcat_and_dropbox(self):
        box = MADE_UP_DROPBOX.split("=" * 40 + "\n2026-12-25 05:02")[0]
        out = self.fails("java-crash", "IllegalStateException: row 17 of 20", logcat=START + MADE_UP_JAVA, files={"boot-1.dropbox": box})
        self.assertIn("| 1 **FAIL** |", self.row(out, "**java-crash**"))

    LOST = "Drop box contents: 1 entries\n\n========================================\n2026-12-25 05:01:02 system_app_crash (contents lost)\n"

    def test_a_dropbox_entry_without_contents_that_logcat_has_too(self):
        out = self.fails("java-crash", "IllegalStateException: row 17 of 20", logcat=START + MADE_UP_JAVA, files={"boot-1.dropbox": self.LOST, "boot-2.dropbox": self.LOST})
        self.assertIn("| 1 **FAIL** |", self.row(out, "**java-crash**"))
        self.assertNotIn("without a name", out)

    def test_a_dropbox_entry_without_contents_that_nothing_else_tells_of(self):
        self.fails("java-crash", "whose contents Android threw away", files={"boot-1.dropbox": self.LOST})

    def test_made_up_dropbox_alone(self):
        self.shard("kvm")
        self.shard("soft", files={"boot-1.dropbox": MADE_UP_DROPBOX, "anr/1-anr_2026": MADE_UP_ANR_FILE})
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        for rule in ("java-crash", "anr", "watchdog"):
            self.assertIn("| 1 **FAIL** | 0 ok |", self.row(out, f"**{rule}**"))

    def test_made_up_dropbox_that_cannot_be_read(self):
        self.fails("complete", "says it has 4 entries", files={"boot-1.dropbox": MADE_UP_DROPBOX.replace("2026-12-25", "25 Dec")})

    def test_made_up_watchdog(self):
        self.fails("system-server", "started again: watchdog: Blocked in handler", logcat=START + MADE_UP_WATCHDOG)

    def test_tombstone_and_logcat_are_one_crash(self):
        # A tombstone's text is what debuggerd logs: made from the real crash's lines, which process 536 wrote.
        lines = [line for line in real("kvm-surfaceflinger.logcat").splitlines() if "  536   536 F DEBUG" in line or "pid 507" in line]
        tombstone = "\n".join(line.split("F DEBUG   : ")[1] for line in lines if "F DEBUG   : " in line)
        files = {"tombstones/1-tombstone_00": tombstone}
        out = self.fails("native-crash", "Could not initialize Vulkan RenderEngine!", logcat=START + "\n".join(lines), files=files)
        self.assertIn("| 1 **FAIL** |", self.row(out, "**native-crash**"))

    def test_made_up_oops_is_one_fault(self):
        out = self.fails("kernel-fault", "BUG: unable to handle page fault", log=MADE_UP_OOPS)
        self.assertIn("| 1 **FAIL** |", self.row(out, "**kernel-fault**"))

    def test_made_up_warning(self):
        self.fails("kernel-warning", "WARNING: CPU: 0 PID: 77", log=MADE_UP_WARNING)

    def test_made_up_warning_with_a_caller(self):
        self.fails("kernel-warning", "WARNING: CPU: 0 PID: 77", log=MADE_UP_WARNING.replace("] ", "][    C0] ", 1))

    def test_made_up_warning_on_both_is_known_by_its_function(self):
        self.shard("kvm", log=MADE_UP_WARNING.replace("61.", "99.").replace("PID: 77", "PID: 5"))
        self.shard("soft", log=MADE_UP_WARNING)
        self.assertEqual(self.check("soak")[0], 0)

    def test_made_up_warning_elsewhere_on_kvm(self):
        self.shard("kvm", log=MADE_UP_WARNING.replace("run_timer_softirq", "tick_nohz_idle_enter"))
        self.shard("soft", log=MADE_UP_WARNING)
        self.assertEqual(self.check("soak")[0], 1)

    def test_made_up_hung_task(self):
        self.fails("kernel-warning", "blocked for more than 120 seconds", log=MADE_UP_HUNG)

    def test_made_up_trap(self):
        self.fails("kernel-trap", "trap invalid opcode", log=MADE_UP_TRAP)

    def test_made_up_guest_fault(self):
        self.fails("emu-fault", "triple fault", log=MADE_UP_GUEST_FAULT)

    def test_made_up_panic_in_a_thread_of_emu(self):
        self.fails("emu-fault", "virtio/net.rs", log=MADE_UP_PANIC)

    # What the driver noted.

    def test_steps(self):
        steps = {w: w for w in ("boot", "reboot", "stop", "webview", "frames", "camera", "files")}
        for what, rule in {**steps, "shell": "answers", "emu": "answers"}.items():
            with self.subTest(what):
                self.fails(rule, "no such luck", events=[{"what": what, "note": "no such luck"}])
                for d in self.dir.iterdir():
                    shutil.rmtree(d)

    def test_a_step_that_fails_on_kvm_too(self):
        self.shard("kvm", events=[{"what": "camera", "note": "no picture in 60 s"}])
        self.shard("soft", events=[{"what": "camera", "note": "no picture in 360 s"}])
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("0 of 1, the image's own", self.row(out, "**camera**"))

    def webviews(self, arm, failed, tried):
        no = {"what": "webview", "note": "no answer in 90 s"}
        self.shard(arm, events=[no] * failed + [{"what": "webview", "ok": True}] * (tried - failed))

    def test_a_step_that_fails_far_oftener_than_on_kvm(self):
        self.webviews("kvm", 4, 149)
        self.webviews("soft", 3, 5)
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("**FAIL**", self.row(out, "**webview**"))
        self.assertIn("kvm x4 (4 of 150)", out)

    def test_a_step_that_fails_as_often_on_qemu_as_slow_as_the_translator(self):
        self.webviews("kvm", 4, 149)
        self.webviews("qemu", 1, 5)
        self.webviews("soft", 3, 5)
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("the image's own", self.row(out, "**webview**"))
        self.assertIn("**webview fails more often on soft than on KVM**: 3 of 6, KVM 4 of 150, QEMU 1 of 6; more than chance explains.", out)
        self.assertIn("1 of 6: fails from 6 of 6", self.row(out, "webview | soft | 3 of 6"))

    def test_how_much_a_pass_can_hide(self):
        self.shard("kvm")
        self.shard("soft")
        out = self.check("soak")[1]
        self.assertIn("up to 95% of tries, unseen", self.row(out, "webview | soft | 0 of 1"))
        self.assertIn("soft, 0.3 hours and 1 boots: a crash, ANR or kernel warning that isn't listed can still come 8.9 times an hour", out)

    def test_kvm_without_stretched_timeouts_is_told(self):
        self.shard("kvm", timeouts=1)
        self.shard("soft")
        self.assertIn("KVM ran without Android's timeouts stretched", self.check("soak")[1])

    def test_an_arm_on_another_cpu_than_its_own_fails(self):
        self.shard("kvm", events=[{"what": "cpu", "ok": True}])
        self.shard("soft", events=[{"what": "cpu", "note": "emu has opened KVM, on the arm soft"}])
        self.shard("qemu", events=[{"what": "cpu", "note": "emu has opened KVM, on the arm qemu"}])
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertEqual(self.row(out, "**cpu**").count("**FAIL**"), 2)

    def test_too_few_tries(self):
        self.shard("kvm")
        self.shard("soft", asked={"tries": 15}, rounds=9)
        code, out = self.check("soak")
        self.assertEqual(code, 1, out)
        self.assertIn("9 of 15 tries", out)

    def test_a_step_only_kvm_got_to_has_not_passed(self):
        self.shard("kvm", events=[{"what": "camera", "ok": True}])
        self.shard("soft", events=[{"what": "camera", "ok": None, "note": "cut off"}])
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("| can't: cut off |", self.row(out, "**camera**"))
        self.assertIn("Neither passed nor failed, for want of something to go by: camera on soft.", out)

    def test_a_step_that_never_worked_on_kvm_tells_nothing(self):
        wrong = {"what": "camera", "note": "TypeError in the page"}
        self.shard("kvm", events=[wrong])
        self.shard("soft", events=[wrong])
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("camera, which never worked on the control", out)

    def test_an_anr_of_a_process_that_gave_no_stacks(self):
        self.shard("kvm")
        self.shard("soft", files={"anr/1-anr_2026-12-25-09-49-34-895": real("soft-anr-no-stacks.txt")})
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("ANR in com.android.phone: Process ProcessRecord", out)
        self.assertNotIn("can't be read", out)

    def test_a_receivers_anr_without_stacks_is_logcats_own(self):
        name = "anr/1-anr_2026-12-25-10-17-34-770"
        line = real("kvm12-anr-receiver.logcat")
        self.shard("kvm")
        self.shard("soft", logcat=START + line, files={name: real("kvm12-anr-receiver.txt")})
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("| 1 **FAIL** | 0 ok |", self.row(out, "**anr**"))
        self.assertIn("ANR in system: Broadcast of Intent", out)
        self.assertNotIn("can't be read", out)

    def test_the_time_kept_for_logs_isnt_missing(self):
        self.shard("kvm")
        self.shard("soft", ended=1000 + 18 * 60)
        self.assertEqual(self.check("soak")[0], 0)
        self.shard("soft", n=2, ended=1000 + 16 * 60)
        self.assertIn("16 of 20 minutes", self.check("soak")[1])

    # What emu holds.

    def test_memory_grows(self):
        self.fails("memory", "MiB are allowed", grow=lambda i: (300 + 10 * i, 60, 200))

    def test_memory_that_goes_up_and_down(self):
        # As pages come and go; 70 MiB more in the last third are fewer than such a run can tell from none, and 400 are not.
        def wave(more):
            return lambda i: (500 + 47 * (i * 7 % 10) + (more if i > 40 else 0), 60, 200)

        self.shard("kvm")
        soft = self.shard("soft", grow=wave(70))
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("of chance", self.row(out, "**memory**"))
        shutil.rmtree(soft)
        shutil.rmtree(self.dir / "logs-kvm-1")
        self.fails("memory", "MiB are allowed", grow=wave(400))

    def test_the_code_cache_filling_is_no_leak(self):
        self.shard("kvm")
        self.shard("soft", grow=lambda i: (300, 60, 200, min(5 * i, 250)))
        self.assertEqual(self.check("soak")[0], 0)

    def test_what_grows_beside_the_code_cache_is_a_leak(self):
        self.fails("memory", "64 MiB are allowed", grow=lambda i: (300 + min(5 * i, 150), 60, 200, 250))

    def test_the_translator_may_grow_by_what_kvm_does_and_no_more(self):
        self.shard("kvm", grow=lambda i: (300 + 2 * i, 60, 200))
        self.shard("soft", grow=lambda i: (300 + 3 * i, 60, 200))
        self.assertEqual(self.check("soak")[0], 0)
        self.shard("soft", n=2, grow=lambda i: (300 + 10 * i, 60, 200))
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("**FAIL**", self.row(out, "**memory**"))

    def test_threads_grow(self):
        self.fails("threads", "16 to", grow=lambda i: (300, i + 1, 200))

    def test_files_grow(self):
        self.fails("held-files", "are allowed", grow=lambda i: (300, 60, 200 + i))

    def test_too_short_to_tell_whether_it_grows(self):
        self.shard("kvm")
        self.shard("soft", samples=10, grow=lambda i: (300 + 500 * i, 60, 200))
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("| too short to tell | 300 to 300 MiB ok |", self.row(out, "**memory**"))
        self.assertIn("for want of something to go by: memory on soft", out)

    # Runs that aren't whole.

    def test_cut_off(self):
        self.fails("complete", "cut off", ended=None)

    def test_too_few_minutes(self):
        self.fails("complete", "5 of 20 minutes", ended=1300)

    def test_too_few_boots(self):
        self.fails("complete", "1 of 40 boots", asked={"boots": 40})

    def test_no_round(self):
        self.fails("complete", "not one round", rounds=0)

    def test_an_empty_directory_beside_others(self):
        self.shard("kvm")
        self.shard("soft")
        (self.dir / "logs-soft-2").mkdir()
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("logs-soft-2: no usable run.json", out)

    def test_nothing_to_read(self):
        empty = self.dir / "logs-soft-1"
        empty.mkdir()
        self.assertEqual(self.check("soak", empty), (2, ""))
        self.assertEqual(self.check("images", self.dir / "none"), (2, ""))
        self.assertEqual(self.check("nonsense", empty), (2, ""))

    def test_an_arm_is_missing(self):
        self.shard("soft")
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("no logs of KVM", out)

    def job(self, n, *arms, **run):
        """A job as the workflow leaves it: a directory for each arm, all on one host."""
        whole = self.dir / f"logs-host-{n}"
        whole.mkdir()
        for arm in arms:
            self.shard(arm, n, **run).rename(whole / arm.replace("@", "-"))

    def test_a_job_with_every_arm_on_its_host(self):
        self.job(1, "soft", "kvm", "qemu", host_cpu="INTEL(R) XEON(R) PLATINUM 8573C")
        code, out = self.check("soak")
        self.assertEqual(code, 0, out)
        self.assertIn("INTEL(R) XEON(R) PLATINUM 8573C | 20 minutes | 4 | 1 of 1: 2.5 | 0 of 0 | x10 | none |", self.row(out, "logs-host-1/soft"))
        self.assertIn("All of it on Intel's CPUs", out)
        self.job(2, "soft", "kvm", host_cpu="AMD EPYC 7763 64-Core Processor")
        self.assertNotIn("All of it on", self.check("soak")[1])

    def test_each_image_has_its_own_verdict_and_its_own_control(self):
        crash = real("soft-bootanim.logcat").replace("destroyed mutex", "broken mutex")
        self.job(1, "soft", "kvm", image="36:default")
        self.job(2, "soft", "kvm", image="37.2:google_apis", logcat=crash)
        code, out = self.check("soak")
        self.assertEqual((code, out.count("soak on simee's own CPU: pass")), (0, 2), out)
        self.job(3, "soft", image="36:default", logcat=crash)
        code, out = self.check("soak")
        self.assertEqual((code, out.count("own CPU: FAIL"), out.count("own CPU: pass")), (1, 1, 1), out)

    def test_a_job_that_didnt_start_since_others_failed(self):
        self.job(1, "soft", "kvm")
        (self.dir / "logs-host-2").mkdir()
        (self.dir / "logs-host-2/not-started").write_text("2 jobs had failed\n")
        parts = [{"arm": "soft"}, {"arm": "kvm"}]
        code, out = self.check("soak", runs=[{"name": f"host-{n}", "image": "36:default", "parts": parts} for n in (1, 2)])
        self.assertEqual(code, 0, out)
        self.assertIn("1 jobs never started, since others had failed: logs-host-2.", out)

    def test_a_job_of_the_plan_is_missing(self):
        self.job(1, "soft", "kvm")
        plan = [{"name": f"host-{n}", "parts": [{"arm": "soft", "minutes": 20}, {"arm": "kvm", "minutes": 20}]} for n in (1, 2)]
        code, out = self.check("soak", runs=plan)
        self.assertEqual(code, 1)
        self.assertIn("the job host-2/soft left no logs", out)
        self.assertEqual(self.check("soak", runs=plan[:1])[0], 0)

    def test_an_arm_that_its_job_never_got_to(self):
        self.job(1, "soft", "kvm")
        plan = [{"name": "host-1", "parts": [{"arm": a, "minutes": 20} for a in ("soft", "kvm", "qemu")]}]
        code, out = self.check("soak", runs=plan)
        self.assertEqual(code, 1)
        self.assertIn("the job host-1/qemu left no logs", out)

    def test_files_that_are_missing(self):
        missing = {"boot-1.logcat": "no logcat", "boot-1.log": "no boot-1.log", "events.jsonl": "no events.jsonl", "samples.tsv": "samples.tsv"}
        for name, says in missing.items():
            with self.subTest(name):
                self.shard("kvm")
                (self.shard("soft") / name).unlink()
                code, out = self.check("soak")
                self.assertEqual(code, 1)
                self.assertIn(says, out)
                for d in self.dir.iterdir():
                    shutil.rmtree(d)

    def test_an_event_that_cannot_be_read(self):
        self.shard("kvm")
        with (self.shard("soft") / "events.jsonl").open("a") as f:
            f.write('{"t": 12, "what')
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("events.jsonl line 5", out)

    def test_a_log_cannot_leave_its_cell(self):
        note = "a | b ` c <img src=x>\n| **FAIL** | made up |"
        self.shard("kvm")
        self.shard("soft", events=[{"what": "webview", "note": note}])
        out = self.check("soak")[1]
        line = next(line for line in out.splitlines() if "| webview | soft | 1" in line and "x>" in line)
        self.assertIn(r"`a \| b ' c <img src=x> \| **FAIL** \| made up \|`", line)
        self.assertEqual(out.count("made up"), 1)
        self.assertIn(r"A \| B", out)

    def test_overwritten_logcat_is_told(self):
        self.shard("kvm")
        self.shard("soft", logcat=START.splitlines()[1] + "\n")
        code, out = self.check("soak")
        self.assertEqual(code, 0)
        self.assertIn("the start of boot-1.logcat was overwritten", out)

    def test_a_crash_in_a_part_of_logcat_that_was_kept(self):
        files = {"boot-1.logcat.001": real("soft-bootanim.logcat"), "boot-1.logcat.1": "not read beside those that were kept\n"}
        self.shard("kvm")
        self.shard("soft", files=files, logcat="12-25 05:30:00.000  1  1 I x: later\n")
        code, out = self.check("soak")
        self.assertEqual(code, 1)
        self.assertIn("(bootanimation)", out)
        self.assertNotIn("was overwritten", out)


class Images(Case):
    HEAD = "image\tshape\tboard\tboot ms\tdrawn\tcrashes\tkernel faults\tMiB\tnote\n"

    def boots(self, soft):
        """The real rows of KVM, and made-up ones of the translator: {image: (boot ms, drawn, note, logcat)}"""
        d = self.dir / "logs-a"
        d.mkdir()
        rows = [r for r in real("kvm-boots.tsv").splitlines(True)[1:] if r.split("\t")[0] in soft]
        out = [r for r in rows if r.split("\t")[2] == "native"]
        for image, (ms, drawn, note, logcat) in soft.items():
            shape = next(r.split("\t")[1] for r in rows if r.startswith(image))
            out.append(f"{image}\t{shape}\tsoft\t{ms}\t{drawn}\tnone\t0\t2000\t{note}\n")
            where = d / f"{image.replace(':', '-')}-{shape}"
            for board, text in (("soft", logcat), ("native", real("kvm-surfaceflinger.logcat") if image == "37.0:default" else START)):
                (where / board).mkdir(parents=True)
                (where / board / "logcat.gz").write_bytes(gzip.compress(text.encode()))
        (d / "boots.tsv").write_text(self.HEAD + "".join(out))

    def test_each_verdict(self):
        gl = "emu exited: emu: error: this image draws with the host's GL, which simee has none of on Linux (#2239)"
        self.boots(
            {
                "34:default": ("-", "no", gl, ""),
                "35:default": ("151000", "yes", "", START),
                "36:default": ("-", "no", "no boot in 1200 s", START.splitlines()[0] + "\n"),
                "37.0:default": ("190000", "yes", "", real("kvm-surfaceflinger.logcat")),
                "37.2:default": ("201000", "yes", "", real("soft-bootanim.logcat")),
                "36:google_apis_ps16k": ("-", "no", "no boot in 1200 s", START),
            }
        )
        code, out = self.check("images")
        self.assertEqual(code, 1)
        self.assertIn("| not supported |", self.row(out, "34:default"))
        self.assertIn("| 18 | 151 | yes, yes | none | ok |", self.row(out, "35:default"))
        self.assertIn("| 21 | never | yes, no | none | **FAIL** | `no boot in 1200 s; the kernel ran`", self.row(out, "36:default"))
        self.assertIn("| none | ok |", self.row(out, "37.0:default"), "KVM has the same two crashes")
        self.assertIn("1 x bootanimation (bootanimation-mutex)", self.row(out, "37.2:default"))
        self.assertIn("**FAIL** | `native-crash: Fatal signal 6", self.row(out, "37.2:default"))
        self.assertIn("the image's own", self.row(out, "36:google_apis_ps16k"))

    def test_pass(self):
        self.boots({"35:default": ("151000", "yes", "", START), "34:default": ("-", "no", "this image draws with the host's GL", "")})
        code, out = self.check("images")
        self.assertEqual(code, 0, out)

    def test_a_boot_without_a_logcat_says_so(self):
        self.boots({"35:default": ("151000", "yes", "", "")})
        self.assertIn("unknown: no logcat", self.row(self.check("images")[1], "35:default"))

    def test_drew_nothing(self):
        self.boots({"35:default": ("151000", "no", "", START)})
        code, out = self.check("images")
        self.assertEqual(code, 1)
        self.assertIn("booted and drew nothing", out)

    def test_an_image_the_translator_never_got_to(self):
        (self.dir / "logs-a").mkdir()
        rows = [r for r in real("kvm-boots.tsv").splitlines(True) if r.startswith("35:default")]
        (self.dir / "logs-a/boots.tsv").write_text(self.HEAD + rows[0])
        code, out = self.check("images")
        self.assertEqual(code, 1)
        self.assertIn("not booted on soft", out)

    def test_a_job_without_a_table(self):
        self.boots({"35:default": ("151000", "yes", "", START)})
        plan = [{"name": "35-default", "images": ["35:default"], "arms": ["soft"]}, {"name": "x", "images": ["36:default"], "arms": ["soft"]}]
        code, out = self.check("images", runs=plan)
        self.assertEqual(code, 1)
        self.assertIn("36:default: the job x left no boot of it", out)
        (self.dir / "logs-b").mkdir()
        (self.dir / "logs-b/provision.log").write_text("x")
        self.assertIn("logs-b: boots.tsv can't be read", self.check("images")[1])


class Cost(unittest.TestCase):
    """x86-soak-cost.py's figures. MADE UP, after the format of `dumpsys gfxinfo` and of proc(5)."""

    @classmethod
    def setUpClass(cls):
        spec = importlib.util.spec_from_file_location("x86_soak_cost", HERE / "x86-soak-cost.py")
        cls.cost = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.cost)

    def test_reads_gfxinfo_and_stat(self):
        text = "Total frames rendered: 240\nJanky frames: 12 (5.00%)\n50th percentile: 9ms\n90th percentile: 21ms\n"
        self.assertEqual(self.cost.frames(text), (240, 5, 9, 21))
        self.assertIsNone(self.cost.frames("No process found for: a.b"))
        self.assertEqual(self.cost.cpu_seconds("7 (emu (x) y) S 1 2 3 4 5 6 7 8 9 10 300 45 0 0"), 345)

    def test_compares_within_a_round(self):
        def line(n, arm, what, value):
            return {"round": n, "arm": arm, "what": what, "value": value, "job": "a"}

        # The host is twice as slow in round 2, which says nothing about emu.
        lines = [line(n, arm, "first boot, s", v * n) for n in (1, 2) for arm, v in (("kvm", 20), ("kvm+ref2", 22))]
        lines += [line(n, arm, "WebView page: hung", v) for n, arm, v in ((1, "kvm", 1), (2, "kvm", 0), (1, "kvm+ref2", 0))]
        said = self.cost.table(lines)
        self.assertIn("| first boot, s | 30 (20 to 40, 2) | 33 (22 to 44, 2) | +10.0% (higher in 2 of 2 rounds) |", said)
        self.assertIn("| WebView page: hung | 1 of 2 | 0 of 1 |  |", said)


if __name__ == "__main__":
    unittest.main()
