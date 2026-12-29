#!/usr/bin/env python3
"""Throwaway (#4840): how much faster API 36 boots with 4 vCPUs than with 1, on simee's own x86-64 CPU and in patched QEMU, by one emu.

Rule, before the first run: gain = time with 1 vCPU / time with 4. Of simee's gain over QEMU's, a round each, the geometric mean and its 95% interval (t).
Met: its lower end is 0.95 or more, for first and for second boots. Not met: a mean below 0.95. Else undecided. A boot that fails is a result, not dropped.
Run 52412950711: not met, 0.76 and 0.70.

This one asks why, by what was written before it ran. LOAD is four shell loops at once, which no guest makes serial, so its gain is the CPU's own.
- KVM's boots gain no more than soft's, and LOAD gains as much on soft as in QEMU: a boot has no more to give to a faster CPU.
- LOAD gains less on soft than in QEMU: translated code loses more where vCPUs share a core or a cache, and that is ours to fix.
- KVM's boots gain clearly more than soft's: something of ours is serial, and THREADS (each thread's time on a CPU, and waiting for one) says where.
Run 52428891405: KVM's boots gain less than soft's (first 1.36 and 1.54, soft over KVM 1.13, 1.05 to 1.21). LOAD said nothing: the guest's shell counts in 32 bits.

`load` measures LOAD again, its times subtracted here. By what was written before it ran, of a ratio's geometric mean and 95% interval:
- LOAD's gain, soft's over QEMU's: as much when the interval's lower end is 0.95 or more, less when the mean is below 0.95, else undecided.
- SHARE is the time of two loops on one core's two hardware threads over that on two cores. Soft's over KVM's 1.05 or less at the interval's upper end:
  what translated code loses on a shared core is what any code loses there, and QEMU gains more because its code leaves more of a core idle.
  A mean above 1.05: ours loses more than native code, and that is ours to fix. Else undecided.
Neither changes the rule above, or that it isn't met."""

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


def load(loops=4):
    """So many loops at once, in ms by the guest's clock; the least of three."""
    adb = [os.environ["ANDROID_HOME"] + "/platform-tools/adb", "-s", "emulator-5554"]
    one = "(i=0; while [ $i -lt 150000 ]; do i=$((i+1)); done) &"
    subprocess.run(adb + ["wait-for-device"], check=True, timeout=300)
    # The times are subtracted here: the guest's shell counts in 32 bits.
    said = subprocess.run(adb + ["shell", f"for n in 1 2 3; do date +%s%N; {one * loops} wait; date +%s%N; done"], capture_output=True, text=True, timeout=1200)
    at = [int(x) for x in said.stdout.split()]
    if len(at) != 6:
        print("LOAD failed", said, flush=True)
        return None
    times = [(b - a) / 1e6 for a, b in zip(at[::2], at[1::2])]
    assert min(times) > 0, times
    return min(times)


def pin(pid, cpus):
    """Every thread of emu and of what it started, on these CPUs."""
    rows = [r.split() for r in subprocess.run(["ps", "-eo", "pid,ppid"], capture_output=True, text=True).stdout.splitlines()[1:]]
    below = {str(pid)}
    for _ in range(4):
        below |= {a for a, b in rows if b in below}
    for d in below:
        subprocess.run(["taskset", "-a", "-p", "-c", ",".join(map(str, cpus)), d], stdout=subprocess.DEVNULL)


def loads(pid, cores):
    """ms by name: four loops, and with 4 vCPUs also one, and two on one core and on two."""
    got = {"load": load()}
    if cores == 4:
        every = sorted(os.sched_getaffinity(0))
        cpu = [sorted(int(x) for x in re.split("[,-]", Path(f"/sys/devices/system/cpu/cpu{c}/topology/thread_siblings_list").read_text().strip())) for c in every]
        pairs = sorted({tuple(c) for c in cpu})
        got["one"] = load(1)
        if len(pairs) == 2 and all(len(p) == 2 for p in pairs):
            for name, cpus in (("shared", pairs[0]), ("apart", (pairs[0][0], pairs[1][0])), ("shared2", pairs[1]), ("apart2", (pairs[0][1], pairs[1][1]))):
                pin(pid, cpus)
                got[name] = load(2)
            pin(pid, every)
        else:
            print("PAIRS", pairs, flush=True)
    return got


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
    said, ms = (threads(p.pid), {}) if took else ("", {})
    right = p.poll() is None and qemu_below(p.pid) == (cpu == "qemu")
    if p.poll() is None:
        # What a boot starts is over by then.
        time.sleep(45 if took and loaded else 10)
        if took and loaded:
            ms = loads(p.pid, cores)
        p.send_signal(signal.SIGINT)
        try:
            p.wait(120)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
    assert took is None or right, f"{cpu} doesn't run on what it says"
    return took, 100 * (steal1 - steal0) / max(all1 - all0, 1), said, ms


def measure(emu, runner, rounds, loaded=("second",)):
    avd = Path(os.environ["ANDROID_AVD_HOME"])
    for n in range(rounds):
        k = (2 * runner + n) % 6
        for cpu, cores in ARMS[k:] + ARMS[:k]:
            shutil.rmtree(avd / "bench.avd", ignore_errors=True)
            subprocess.run(["cp", "-r", "--sparse=always", avd / "bench.virgin", avd / "bench.avd"], check=True)
            for which in ("first", "second") if "second" in loaded else loaded:
                time.sleep(5)
                took, steal, said, ms = boot(emu, cpu, cores, f"out/{n}-{cpu}{cores}-{which}.log", which in loaded)
                print(f"BOOT\t{runner}\t{n}\t{cpu}\t{cores}\t{which}\t{took and round(took, 1)}\tsteal {steal:.1f} %", flush=True)
                print(f"THREADS\t{runner}\t{n}\t{cpu}\t{cores}\t{which}\t{said}", flush=True)
                for name, t in ms.items():
                    print(f"BOOT\t{runner}\t{n}\t{cpu}\t{cores}\t{name}\t{t and round(t, 1)}\tms", flush=True)


def table(lines):
    got = {}
    for m in re.finditer(r"BOOT\t(\d+)\t(\d+)\t(\w+)\t(\d)\t(\w+)\t([\d.]+|None)", lines):
        got[m[5], m[1], m[2], m[3], m[4]] = None if m[6] == "None" else float(m[6])
    for which, other in [(w, o) for w in ("first", "second", "load") for o in ("qemu", "kvm") if any(k[0] == w for k in got)]:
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
        if k < 2:
            print(which, other, "too few rounds")
            continue
        mean = sum(ratios) / k
        half = T95[k] * math.sqrt(sum((x - mean) ** 2 for x in ratios) / (k - 1) / k)
        med = lambda c, v: sorted(x for key, x in got.items() if key[0] == which and key[3:] == (c, v) and x)[k // 2]
        g = {c: math.exp(sum(map(math.log, gains[c])) / k) for c in gains}
        print(f"{which}: {k} rounds; medians soft {med('soft', '1')} -> {med('soft', '4')}, {other} {med(other, '1')} -> {med(other, '4')}; "
              f"gain soft {g['soft']:.2f}, {other} {g[other]:.2f}; soft over {other} {math.exp(mean):.3f} ({math.exp(mean - half):.3f} to {math.exp(mean + half):.3f})")
    share = {}
    for r, n, c in {(k[1], k[2], k[3]) for k in got if k[0] == "shared"}:
        t = [got.get((w, r, n, c, "4")) for w in ("shared", "shared2", "apart", "apart2")]
        if None in t:
            print("share", r, n, c, "incomplete:", t)
        else:
            share[r, n, c] = math.log((t[0] + t[1]) / (t[2] + t[3]))
    for c in ("soft", "qemu", "kvm"):
        rows = [v for k, v in share.items() if k[2] == c]
        if rows:
            print(f"share {c}: {len(rows)} rounds, {math.exp(sum(rows) / len(rows)):.3f}")
    for other in ("kvm", "qemu"):
        d = [v - share[k[0], k[1], other] for k, v in share.items() if k[2] == "soft" and (k[0], k[1], other) in share]
        if len(d) > 1:
            mean = sum(d) / len(d)
            half = T95[len(d)] * math.sqrt(sum((x - mean) ** 2 for x in d) / (len(d) - 1) / len(d))
            print(f"share, soft over {other}: {math.exp(mean):.3f} ({math.exp(mean - half):.3f} to {math.exp(mean + half):.3f})")


if sys.argv[1] == "table":
    table(sys.stdin.read())
else:
    measure(sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), tuple(sys.argv[4:]) or ("second",))
