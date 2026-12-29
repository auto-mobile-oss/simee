#!/usr/bin/env python3
"""What a device does after boot: guest CPU per process and emu's CPU per thread, a sample a second (#2720).

    post-boot-sample.py record ADB SERIAL EMU_PID SECONDS OUT.json
    post-boot-sample.py report OUT.json...
"""
import collections, glob, json, re, statistics, subprocess, sys, time

LOOP = "while :; do echo @t; cat /proc/uptime; cat /proc/[0-9]*/stat 2>/dev/null; echo @end; sleep 1; done"


def stat(line):
    m = re.match(r"(\d+) \((.*)\) (.*)", line)
    if not m:
        return None
    f = m.group(3).split()
    return m.group(1), m.group(2), int(f[11]) + int(f[12]), f[19]


def host(pid):
    out = {}
    for p in glob.glob(f"/proc/{pid}/task/*/stat"):
        try:
            s = stat(open(p).read())
        except OSError:
            continue
        if s:
            out[f"{s[0]}:{s[3]}"] = (s[1], s[2])
    return out


def record(adb, serial, pid, seconds, path):
    t0 = time.monotonic()
    p = subprocess.Popen([adb, "-s", serial, "shell", LOOP], stdout=subprocess.PIPE, text=True, errors="replace")
    samples, cur = [], None
    for line in p.stdout:
        line = line.strip()
        if line == "@t":
            cur = {"t": time.monotonic() - t0, "guest": {}, "host": host(pid)}
        elif line == "@end" and cur:
            samples.append(cur)
            cur = None
            if time.monotonic() - t0 > seconds:
                break
        elif cur is not None:
            s = stat(line)
            if s:
                cur["guest"][f"{s[0]}:{s[3]}"] = (s[1], s[2])
    p.kill()
    names = {}
    ps = subprocess.run([adb, "-s", serial, "shell", "ps -A -o PID,ARGS"], capture_output=True, text=True, errors="replace").stdout
    for l in ps.splitlines()[1:]:
        f = l.split(None, 1)
        if len(f) == 2:
            names[f[0]] = f[1][:90]
    json.dump({"samples": samples, "names": names}, open(path, "w"))


def kind(name):
    n = re.sub(r"[-_:]?\d+$", "", name)
    return "vcpu" if n.startswith("vcpu") else n


def spent(samples, key, lo, hi, label):
    """CPU seconds per label between two times; a process that starts in between counts from zero."""
    got, last = collections.Counter(), {}
    for s in samples:
        for k, (name, ticks) in s[key].items():
            before = last.get(k, ticks if s is samples[0] else 0)
            if lo < s["t"] <= hi:
                got[label(k, name)] += (ticks - before) / 100
            last[k] = ticks
    return got


def report(paths):
    runs = [json.load(open(p)) for p in paths]
    end = min(r["samples"][-1]["t"] for r in runs)
    spans = [(0, 5), (5, 10), (10, 20), (20, 30), (30, 45), (45, 60), (60, end)]
    print(f"{len(runs)} boots; seconds after `boot completed`; medians.\n")
    for key, title, label in (("guest", "Guest process", None), ("host", "emu thread", lambda k, n: kind(n))):
        tables = []
        for r in runs:
            lab = label or (lambda k, n, r=r: r["names"].get(k.split(":")[0], n).split()[0].rsplit("/", 1)[-1])
            tables.append([spent(r["samples"], key, lo, hi, lab) for lo, hi in spans])
        names = {n for t in tables for c in t for n in c}
        med = lambda n, i: statistics.median(t[i][n] for t in tables)
        rows = sorted(names, key=lambda n: -sum(med(n, i) for i in range(len(spans))))
        print(f"| {title}, CPU seconds | " + " | ".join(f"{a:.0f} to {b:.0f}" for a, b in spans) + " | all |")
        print("|---|" + "---|" * (len(spans) + 1))
        tot = [statistics.median(sum(t[i].values()) for t in tables) for i in range(len(spans))]
        print("| **all** | " + " | ".join(f"**{x:.1f}**" for x in tot) + f" | **{sum(tot):.1f}** |")
        print("| cores busy | " + " | ".join(f"{x / (b - a):.2f}" for x, (a, b) in zip(tot, spans)) + " | |")
        for n in rows[:28]:
            v = [med(n, i) for i in range(len(spans))]
            print(f"| `{n}` | " + " | ".join(f"{x:.2f}" for x in v) + f" | {sum(v):.2f} |")
        print()


if sys.argv[1] == "record":
    record(sys.argv[2], sys.argv[3], sys.argv[4], float(sys.argv[5]), sys.argv[6])
else:
    report(sys.argv[2:])
