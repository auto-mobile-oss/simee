#!/usr/bin/env python3
"""Throwaway (#4840): how much faster API 36 boots with 4 vCPUs than with 1, on simee's own x86-64 CPU and in patched QEMU, by one emu.

Rule, before the first run: gain = time with 1 vCPU / time with 4. Of simee's gain over QEMU's, a round each, the geometric mean and its 95% interval (t).
Met: its lower end is 0.95 or more, for first and for second boots. Not met: a mean below 0.95. Else undecided. A boot that fails is a result, not dropped.
Run 52412950711: not met, 0.76 and 0.70.

This one asks why, by what was written before it ran. LOAD is four shell loops at once, which no guest makes serial, so its gain is the CPU's own.
- KVM's boots gain no more than soft's, and LOAD gains as much on soft as in QEMU: a boot has no more to give to a faster CPU.
- LOAD gains less on soft than in QEMU: translated code loses more where vCPUs share a core or a cache, and that is ours to fix.
- KVM's boots gain clearly more than soft's: something of ours is serial, and THREADS (each thread's time on a CPU, and waiting for one) says where."""

import math
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

ARMS = [("soft", 1), ("qemu", 4), ("kvm", 1), ("soft", 4), ("qemu", 1), ("kvm", 4)]
T95 = {2: 12.71, 3: 4.30, 4: 3.18, 5: 2.78, 6: 2.57, 7: 2.45, 8: 2.36, 9: 2.31, 10: 2.26, 11: 2.23, 12: 2.20}


def qemu_below(pid):
    """Whether a QEMU runs that emu started."""
    said = subprocess.run(["ps", "-eo", "pid,ppid,args"], capture_output=True, text=True).stdout
    rows = [r.split(None, 2) for r in said.splitlines()[1:]]
    below = {str(pid)}
    for _ in range(4):
        below |= {r[0] for r in rows if r[1] in below}
    return any("qemu-system-x86_64" in r[2] for r in rows if r[0] in below)


def threads(pid):
    """Each thread of emu and of what it started: its name, seconds on a CPU, and seconds ready but waiting for one."""
    rows = [r.split() for r in subprocess.run(["ps", "-eo", "pid,ppid"], capture_output=True, text=True).stdout.splitlines()[1:]]
    below = {str(pid)}
    for _ in range(4):
        below |= {a for a, b in rows if b in below}
    got = []
    for d in below:
        for task in Path(f"/proc/{d}/task").glob("*"):
            try:
                ran, waited, _ = (task / "schedstat").read_text().split()
                got.append((int(ran) / 1e9, int(waited) / 1e9, (task / "comm").read_text().strip()))
            except OSError:
                pass
    got.sort(reverse=True)
    return f"all {sum(g[0] for g in got):.1f}+{sum(g[1] for g in got):.1f} " + " ".join(f"{c.replace(' ', '_')}={a:.1f}+{b:.1f}" for a, b, c in got[:9])


def load():
    """Four loops at once, in ms by the guest's clock; the least of three."""
    adb = os.environ["ANDROID_HOME"] + "/platform-tools/adb"
    one = "(i=0; while [ $i -lt 150000 ]; do i=$((i+1)); done) &"
    said = subprocess.run([adb, "-s", "emulator-5554", "shell", f"for n in 1 2 3; do a=$(date +%s%N); {one * 4} wait; b=$(date +%s%N); echo $(((b-a)/1000000)); done"],
                          capture_output=True, text=True, timeout=600)
    times = [int(x) for x in said.stdout.split()]
    if len(times) != 3:
        print("LOAD failed", said, flush=True)
        return None
    return min(times)


def stat():
    f = [int(x) for x in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]
    return sum(f), f[7]


def boot(emu, cpu, cores, log, loaded):
    env = {**os.environ, "EMU_TIMEOUT_MULTIPLIER": "10"}
    if cpu == "qemu":
        env["EMU_X86_BOARD"] = "qemu"
    cmd = [emu, "-accel", "on" if cpu == "kvm" else "off", "-avd", "bench", "-port", "5554", "-cores", str(cores), "-memory", "2048", "-no-window", "-no-audio", "-no-boot-anim", "-verbose"]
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
    said, ms = (threads(p.pid), None) if took else ("", None)
    right = p.poll() is None and qemu_below(p.pid) == (cpu == "qemu")
    if p.poll() is None:
        # What a boot starts is over by then.
        time.sleep(45 if took and loaded else 10)
        if took and loaded:
            ms = load()
        p.send_signal(signal.SIGINT)
        try:
            p.wait(120)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
    assert took is None or right, f"{cpu} doesn't run on what it says"
    return took, 100 * (steal1 - steal0) / max(all1 - all0, 1), said, ms


def measure(emu, runner, rounds):
    avd = Path(os.environ["ANDROID_AVD_HOME"])
    for n in range(rounds):
        k = (2 * runner + n) % 6
        for cpu, cores in ARMS[k:] + ARMS[:k]:
            shutil.rmtree(avd / "bench.avd", ignore_errors=True)
            subprocess.run(["cp", "-r", "--sparse=always", avd / "bench.virgin", avd / "bench.avd"], check=True)
            for which in ("first", "second"):
                time.sleep(5)
                took, steal, said, ms = boot(emu, cpu, cores, f"out/{n}-{cpu}{cores}-{which}.log", which == "second")
                print(f"BOOT\t{runner}\t{n}\t{cpu}\t{cores}\t{which}\t{took and round(took, 1)}\tsteal {steal:.1f} %", flush=True)
                print(f"THREADS\t{runner}\t{n}\t{cpu}\t{cores}\t{which}\t{said}", flush=True)
                if which == "second":
                    print(f"BOOT\t{runner}\t{n}\t{cpu}\t{cores}\tload\t{ms}\tms", flush=True)


def table(lines):
    got = {}
    for m in re.finditer(r"BOOT\t(\d+)\t(\d+)\t(\w+)\t(\d)\t(\w+)\t([\d.]+|None)", lines):
        got[m[5], m[1], m[2], m[3], m[4]] = None if m[6] == "None" else float(m[6])
    for which, other in [(w, o) for w in ("first", "second", "load") for o in ("qemu", "kvm")]:
        ratios, gains = [], {"soft": [], other: []}
        for r, n in sorted({k[1:3] for k in got}):
            t = {(c, v): got.get((which, r, n, c, v)) for c in gains for v in "14"}
            if None in t.values():
                print(which, r, n, "incomplete or failed:", t)
                continue
            g = {c: t[c, "1"] / t[c, "4"] for c in gains}
            for c in gains:
                gains[c].append(g[c])
            ratios.append(math.log(g["soft"] / g[other]))
        k = len(ratios)
        mean = sum(ratios) / k
        half = T95[k] * math.sqrt(sum((x - mean) ** 2 for x in ratios) / (k - 1) / k)
        med = lambda c, v: sorted(x for key, x in got.items() if key[0] == which and key[3:] == (c, v) and x)[k // 2]
        g = {c: math.exp(sum(map(math.log, gains[c])) / k) for c in gains}
        print(f"{which}: {k} rounds; medians soft {med('soft', '1')} -> {med('soft', '4')}, {other} {med(other, '1')} -> {med(other, '4')}; "
              f"gain soft {g['soft']:.2f}, {other} {g[other]:.2f}; soft over {other} {math.exp(mean):.3f} ({math.exp(mean - half):.3f} to {math.exp(mean + half):.3f})")


if sys.argv[1] == "table":
    table(sys.stdin.read())
else:
    measure(sys.argv[1], int(sys.argv[2]), int(sys.argv[3]))
