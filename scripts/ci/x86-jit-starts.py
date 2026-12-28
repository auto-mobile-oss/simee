#!/usr/bin/env python3
"""Throwaway (#4838): cold starts of an app whose hot methods ART's JIT compiles each time, with x86-soak.py's options.

Good: every start answers with the right numbers and has compiled 100 methods more than the idle app in its new process, no process of the app crashed, and
the crash on purpose at the end is seen."""

import importlib.util
import re
import sys
import time
from pathlib import Path

EXPECTED = "e588a00c 640a254b"
spec = importlib.util.spec_from_file_location("soak", Path(__file__).with_name("x86-soak.py"))
soak = importlib.util.module_from_spec(spec)
spec.loader.exec_module(soak)
APP = soak.APP


class Starts(soak.Soak):
    def crash_lines(self):
        """Lines of the app's crashes, and of others'."""
        text = self.shell("logcat -b crash -d", seconds=60 * self.slow)
        lines = re.findall(r"(?m)^.*(?:Fatal signal|FATAL EXCEPTION|>>> ).*$", text)
        return [x for x in lines if APP in x or "simee" in x], lines

    def compiled(self, pid):
        self.shell(f"rm -f /data/anr/trace_*; kill -3 {pid}")
        for _ in range(60):
            time.sleep(0.5)
            said = self.shell("cat /data/anr/trace_* 2>/dev/null | grep 'Total number of JIT'")
            # The last of those lines, so that the dump is all there.
            if "code cache collections" in said:
                return sum(int(n) for n in re.findall(r"Total number of JIT (?:baseline |optimized )?compilations: (\d+)", said))
        return None

    def graphics(self, count):
        if self.emu is None:
            self.start()
        self.until = self.work_end
        assert self.is_root, "the image gives no root"
        assert self.install(), "the app isn't installed"
        self.shell("logcat -b crash -c")
        good, least = 0, None
        # What the same app has compiled that does nothing: Android's own code, for a debuggable app.
        idle = []
        for _ in range(3):
            ok, note = self.ask("idle", 60)
            idle.append(self.compiled(self.shell(f"pidof {APP}").strip()))
        print("START idle compiled", idle, flush=True)
        if None in idle:
            print("TRACE", self.shell("ls -l /data/anr; cat /data/anr/trace_* 2>/dev/null | grep -i jit | head -30"), flush=True)
            raise SystemExit("stopped: no count of compiled methods")
        base = max(idle)
        began = time.monotonic()
        for n in range(1, count + 1):
            self.until = min(time.monotonic() + 240, self.work_end)
            at = time.monotonic()
            try:
                ok, note = self.ask("jit", 60)
                pid = self.shell(f"pidof {APP}").strip()
                jit = self.compiled(pid) if pid.isdigit() else None
            except soak.Late as e:
                ok, note, pid, jit = False, f"late: {e}", "", None
            fine = ok is True and note.strip() == EXPECTED and jit is not None and jit >= base + 100
            good += fine
            least = jit if least is None else min(least, jit or 0)
            print(f"START {n} {'ok' if fine else 'BAD'} pid {pid} compiled {jit} in {time.monotonic() - at:.1f} s: {ok} {note}", flush=True)
            if n == 1:
                self.until = self.work_end
                print("DEXOPT", " ".join(self.shell(f"dumpsys package dexopt | grep -A 4 '\\[{APP}\\]'").split()), flush=True)
        took = time.monotonic() - began
        self.until = self.work_end
        ours, every = self.crash_lines()
        for line in every:
            print("CRASH", line, flush=True)
        self.shell(f"am start -S -W -n {APP}/.Main --es do signal")
        time.sleep(5 * self.slow)
        planted = len(self.crash_lines()[0]) > len(ours)
        verdict = good == count and not ours and planted
        print(f"RESULT {self.args.arm}: {good} of {count} good, least compiled {least}, idle {base} at most, {len(ours)} crash lines of the app, {len(every)} of all, "
              f"crash on purpose {'seen' if planted else 'MISSED'}, {took:.0f} s: {'PASS' if verdict else 'FAIL'}", flush=True)
        self.verdict = verdict


soak.Soak = Starts
sys.exit(soak.main())
