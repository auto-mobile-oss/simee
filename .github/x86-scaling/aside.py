#!/usr/bin/env python3
"""Throwaway (#4840): shell calls and first boots of API 36 with 4 vCPUs, by emu from main and by one with the fix, in turns.

Each call is a new shell with random addresses. It clashes when its `sh` and its `libc.so` have pages of code whose numbers are the same modulo 4096.

Limits, written before the first run. Times are relative to the median of the calls in the same boot that don't clash; intervals are 95 %, by bootstrap over calls.
1. The cause: with main's emu, clashing calls take longer: the interval of their mean begins above 1.05.
2. The fix: with the fixed emu the interval of the clashing calls' mean ends at 1.05 or below, and no clashing call takes 1.5 or more unless one that doesn't clash does.
3. No cost: the geometric mean over rounds of fixed over main is 1.02 or less for the calls that don't clash (their medians), and for first boots.
A boot that fails is a result."""

import math
import os
import random
import re
import shutil
import signal
import statistics
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ADB = [os.environ.get("ANDROID_HOME", "") + "/platform-tools/adb", "-s", "emulator-5554"]
SCRIPT = "grep ' r-xp ' /proc/$$/maps; date +%s%N; i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done; date +%s%N"


def call(_):
    said = subprocess.run(ADB + ["shell", SCRIPT], capture_output=True, text=True, timeout=300)
    lines = said.stdout.split("\n")
    at = [int(x) for x in lines if x.strip().isdigit()]
    code = {"sh": set(), "libc.so": set()}
    for line in lines:
        name = line.rsplit("/", 1)[-1].strip()
        if " r-xp " in line and name in code:
            a, b = (int(x, 16) >> 12 for x in line.split()[0].split("-"))
            code[name] |= {p % 4096 for p in range(a, b)}
    if len(at) != 2 or not all(code.values()):
        print("CALL failed", said, flush=True)
        return None
    return (at[1] - at[0]) / 1e6, len(code["sh"] & code["libc.so"])


def one(name, emu, tag, batches):
    avd = Path(os.environ["ANDROID_AVD_HOME"])
    shutil.rmtree(avd / "bench.avd", ignore_errors=True)
    subprocess.run(["cp", "-R", "--sparse=always", avd / "bench.virgin", avd / "bench.avd"], check=True)
    log = Path(f"out/{tag}-{name}.log")
    cmd = [emu, "-accel", "off", "-avd", "bench", "-port", "5554", "-cores", "4", "-memory", "2048", "-no-window", "-no-audio", "-no-boot-anim", "-verbose"]
    began = time.monotonic()
    with open(log, "wb") as to:
        p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=to, stderr=to, env={**os.environ, "EMU_TIMEOUT_MULTIPLIER": "10"})
    took = None
    try:
        while time.monotonic() - began < 900 and p.poll() is None:
            if b"emu: boot completed in" in log.read_bytes():
                took = time.monotonic() - began
                break
            time.sleep(0.25)
        print(f"BOOT\t{tag}\t{name}\t{took and round(took, 1)}", flush=True)
        if took:
            time.sleep(45)
            subprocess.run(ADB + ["wait-for-device"], check=True, timeout=300)
            with ThreadPoolExecutor(4) as pool:
                for _ in range(batches):
                    for got in pool.map(call, range(4)):
                        if got:
                            print(f"CALL\t{tag}\t{name}\t{got[0]:.0f}\t{got[1]}", flush=True)
    finally:
        if p.poll() is None:
            p.send_signal(signal.SIGINT)
            try:
                p.wait(120)
            except subprocess.TimeoutExpired:
                p.kill()


def interval(xs):
    r = random.Random(1)
    means = sorted(statistics.mean(r.choices(xs, k=len(xs))) for _ in range(4000))
    return statistics.mean(xs), means[100], means[3899]


def table(text):
    calls, boots = {}, {}
    for tag, name, ms, pages in re.findall(r"CALL\t(\S+)\t(\w+)\t(\d+)\t(\d+)", text):
        calls.setdefault((tag, name), []).append((int(ms), int(pages)))
    for tag, name, s in re.findall(r"BOOT\t(\S+)\t(\w+)\t([\d.]+|None)", text):
        boots[tag, name] = None if s == "None" else float(s)
    usual = {k: statistics.median(ms for ms, pages in v if not pages) for k, v in calls.items()}
    for name in ("main", "fixed"):
        clash = [ms / usual[k] for k, v in calls.items() if k[1] == name for ms, pages in v if pages]
        other = [ms / usual[k] for k, v in calls.items() if k[1] == name for ms, pages in v if not pages]
        print(f"{name}: {len(clash)} clash, mean %.3f (%.3f to %.3f), most {max(clash):.2f}; {len(other)} don't, mean %.3f (%.3f to %.3f), most {max(other):.2f}" % (*interval(clash), *interval(other)))
    for what, of in (("calls that don't clash", usual), ("first boots", boots)):
        tags = sorted({t for t, _ in of})
        print(what, {t: (of.get((t, "main")), of.get((t, "fixed"))) for t in tags})
        logs = [math.log(of[t, "fixed"] / of[t, "main"]) for t in tags if of.get((t, "main")) and of.get((t, "fixed"))]
        print(f"{what}: fixed over main {math.exp(statistics.mean(logs)):.3f} in {len(logs)} rounds, {math.exp(min(logs)):.3f} to {math.exp(max(logs)):.3f}")


if sys.argv[1] == "table":
    table(sys.stdin.read())
else:
    emus = {"main": sys.argv[1], "fixed": sys.argv[2]}
    for n in range(int(sys.argv[4])):
        order = ["main", "fixed"] if (n + int(sys.argv[3])) % 2 == 0 else ["fixed", "main"]
        for name in order:
            one(name, emus[name], f"{sys.argv[3]}.{n}", 60)
