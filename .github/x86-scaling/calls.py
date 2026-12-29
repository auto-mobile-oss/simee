#!/usr/bin/env python3
"""Throwaway (#4840): why a call of four shell loops now and then takes twice as long on simee's own x86-64 CPU (run 52444668888: 3 of 54 calls).

Two boots of API 36 with 4 vCPUs and EMU_X86_COUNT=1: the first one alone, and a second with 100 calls, each a new shell with addresses of its own.

Written before the run. A slow call takes 1.6 times the median or more. Of the lookups at "an address the jump cache doesn't have", beyond the first boot's:
- there are slow calls, and more than half are for "another page has its page's place": two pages of code that share a page number's place are the cause.
- more than half are for "other addresses have its places": the jump cache's lines are.
- else, or without a slow call: not explained by this."""

import os
import re
import signal
import statistics
import subprocess
import sys
import time
from pathlib import Path

ADB = [os.environ["ANDROID_HOME"] + "/platform-tools/adb", "-s", "emulator-5554"]


def boot(emu, log, then):
    env = {**os.environ, "EMU_TIMEOUT_MULTIPLIER": "10", "EMU_X86_COUNT": "1"}
    cmd = [emu, "-accel", "off", "-avd", "bench", "-port", "5554", "-cores", "4", "-memory", "2048", "-no-window", "-no-audio", "-no-boot-anim", "-verbose"]
    with open(log, "wb") as to:
        p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=to, stderr=to, env=env)
    began = time.monotonic()
    try:
        while b"emu: boot completed in" not in Path(log).read_bytes():
            assert time.monotonic() - began < 1200 and p.poll() is None, "no boot"
            time.sleep(0.5)
        time.sleep(45)
        then()
    finally:
        if p.poll() is None:
            p.send_signal(signal.SIGINT)
            p.wait(120)


def calls():
    subprocess.run(ADB + ["wait-for-device"], check=True, timeout=300)
    one = "(i=0; while [ $i -lt 150000 ]; do i=$((i+1)); done) &"
    took = []
    for n in range(100):
        said = subprocess.run(ADB + ["shell", f"grep ' r-xp ' /proc/$$/maps; date +%s%N; {one * 4} wait; date +%s%N"], capture_output=True, text=True, timeout=600)
        lines = said.stdout.split("\n")
        at = [int(x) for x in lines if x.strip().isdigit()]
        if len(at) != 2:
            print("CALL failed", said, flush=True)
            continue
        took.append((at[1] - at[0]) / 1e6)
        maps = " ".join(f"{x.split()[0]}={x.split()[-1].rsplit('/', 1)[-1]}" for x in lines if "r-xp" in x)
        print(f"CALL\t{n}\t{took[-1]:.0f}\t{maps}", flush=True)
    m = statistics.median(took)
    print(f"CALLS {len(took)} median {m:.0f} ms, slow: {[round(t) for t in took if t >= 1.6 * m]}", flush=True)


def counts(log):
    total = {}
    for n, what in re.findall(r"^\s*(\d+) (.+)$", Path(log).read_text(errors="replace"), re.M):
        if "jump" in what:
            total[what.strip()] = total.get(what.strip(), 0) + int(n)
    assert any("jump cache" in w for w in total), "it printed no counts"
    for what, n in sorted(total.items(), key=lambda x: -x[1]):
        print(f"COUNT\t{log}\t{n}\t{what}", flush=True)


boot(sys.argv[1], "out/boot.log", lambda: None)
counts("out/boot.log")
boot(sys.argv[1], "out/calls.log", calls)
counts("out/calls.log")
