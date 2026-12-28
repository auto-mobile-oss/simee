#!/usr/bin/env python3
"""Throwaway (#4840): how much faster API 36 boots with 4 vCPUs than with 1, on simee's own x86-64 CPU and in patched QEMU, by one emu.

Rule, before the first run: gain = time with 1 vCPU / time with 4. Of simee's gain over QEMU's, a round each, the geometric mean and its 95% interval (t).
Met: its lower end is 0.95 or more, for first and for second boots. Not met: a mean below 0.95. Else undecided. A boot that fails is a result, not dropped."""

import math
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

ARMS = [("soft", 1), ("qemu", 4), ("soft", 4), ("qemu", 1)]
T95 = {2: 12.71, 3: 4.30, 4: 3.18, 5: 2.78, 6: 2.57, 7: 2.45, 8: 2.36, 9: 2.31, 10: 2.26, 11: 2.23, 12: 2.20}


def qemu_below(pid):
    """Whether a QEMU runs that emu started."""
    said = subprocess.run(["ps", "-eo", "pid,ppid,args"], capture_output=True, text=True).stdout
    rows = [r.split(None, 2) for r in said.splitlines()[1:]]
    below = {str(pid)}
    for _ in range(4):
        below |= {r[0] for r in rows if r[1] in below}
    return any("qemu-system-x86_64" in r[2] for r in rows if r[0] in below)


def stat():
    f = [int(x) for x in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]
    return sum(f), f[7]


def boot(emu, cpu, cores, log):
    env = {**os.environ, "EMU_TIMEOUT_MULTIPLIER": "10"}
    if cpu == "qemu":
        env["EMU_X86_BOARD"] = "qemu"
    cmd = [emu, "-avd", "bench", "-port", "5554", "-cores", str(cores), "-memory", "2048", "-no-window", "-no-audio", "-no-boot-anim", "-verbose"]
    began, (all0, steal0) = time.monotonic(), stat()
    with open(log, "wb") as to:
        p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=to, stderr=to, env=env)
    took = None
    while time.monotonic() - began < 1200 and p.poll() is None:
        if b"emu: boot completed in" in Path(log).read_bytes():
            took = time.monotonic() - began
            break
        time.sleep(0.25)
    all1, steal1 = stat()
    right = p.poll() is None and qemu_below(p.pid) == (cpu == "qemu")
    if p.poll() is None:
        time.sleep(10)
        p.send_signal(signal.SIGINT)
        try:
            p.wait(120)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
    assert took is None or right, f"{cpu} doesn't run on what it says"
    return took, 100 * (steal1 - steal0) / max(all1 - all0, 1)


def measure(emu, runner, rounds):
    avd = Path(os.environ["ANDROID_AVD_HOME"])
    for n in range(rounds):
        k = (runner + n) % 4
        for cpu, cores in ARMS[k:] + ARMS[:k]:
            shutil.rmtree(avd / "bench.avd", ignore_errors=True)
            subprocess.run(["cp", "-r", "--sparse=always", avd / "bench.virgin", avd / "bench.avd"], check=True)
            for which in ("first", "second"):
                time.sleep(5)
                took, steal = boot(emu, cpu, cores, f"out/{n}-{cpu}{cores}-{which}.log")
                print(f"BOOT\t{runner}\t{n}\t{cpu}\t{cores}\t{which}\t{took and round(took, 1)}\tsteal {steal:.1f} %", flush=True)


def table(lines):
    got = {}
    for m in re.finditer(r"BOOT\t(\d+)\t(\d+)\t(\w+)\t(\d)\t(\w+)\t([\d.]+|None)", lines):
        got[m[5], m[1], m[2], m[3], m[4]] = None if m[6] == "None" else float(m[6])
    for which in ("first", "second"):
        ratios, gains = [], {"soft": [], "qemu": []}
        for r, n in sorted({k[1:3] for k in got}):
            t = {(c, v): got.get((which, r, n, c, v)) for c in gains for v in "14"}
            if None in t.values():
                print(which, r, n, "incomplete or failed:", t)
                continue
            g = {c: t[c, "1"] / t[c, "4"] for c in gains}
            for c in gains:
                gains[c].append(g[c])
            ratios.append(math.log(g["soft"] / g["qemu"]))
        k = len(ratios)
        mean = sum(ratios) / k
        half = T95[k] * math.sqrt(sum((x - mean) ** 2 for x in ratios) / (k - 1) / k)
        med = lambda c, v: sorted(x for key, x in got.items() if key[0] == which and key[3:] == (c, v) and x)[k // 2]
        print(f"{which}: {k} rounds; medians soft {med('soft', '1')} -> {med('soft', '4')} s, qemu {med('qemu', '1')} -> {med('qemu', '4')} s; "
              f"gain soft {math.exp(sum(map(math.log, gains['soft'])) / k):.2f}, qemu {math.exp(sum(map(math.log, gains['qemu'])) / k):.2f}; "
              f"soft over qemu {math.exp(mean):.3f} ({math.exp(mean - half):.3f} to {math.exp(mean + half):.3f})")


if sys.argv[1] == "table":
    table(sys.stdin.read())
else:
    measure(sys.argv[1], int(sys.argv[2]), int(sys.argv[3]))
