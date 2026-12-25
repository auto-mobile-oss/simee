#!/usr/bin/env python3
"""What a guest gets out of several vCPUs, on simee's own CPU, KVM and patched QEMU, and the host itself beside them.

  lab.py initrd <lab> <to>              an initramfs with the static program of lab.c as /init
  lab.py run [options] <kernel> <dir>   every engine in alternated rounds, then one table (`table.md`)

`run` takes what it starts from <dir>: `lab`, `initrd`, `soft` (the test binary `kernel` of emu-x86soft, or `soft-<name>`, one for each
build to compare), `x86_boot` (the example of emu-vmm) and `qemu/bin/qemu-system-x86_64`. What isn't there is left out.
"""
import argparse
import os
import re
import statistics
import subprocess
import sys
import time
from collections import defaultdict
from pathlib import Path

CMDLINE = "8250.nr_uarts=1 console=ttyS0 loglevel=4 no_timer_check panic=-1 rdinit=/init tsc=reliable clocksource=tsc"
QEMU_CPU = "max,-erms,-fsrm,-fzrm,-fsrs,-fsrc,+invtsc"
S_IFDIR, S_IFCHR, S_IFREG = 0o040000, 0o020000, 0o100000


def newc(entries):
    out = b""
    for i, (name, mode, rdev, data) in enumerate([*entries, ("TRAILER!!!", 0, (0, 0), b"")]):
        fields = [i + 1, mode, 0, 0, 1, 0, len(data), 0, 0, *rdev, len(name) + 1, 0]
        out += b"070701" + b"".join(b"%08x" % f for f in fields) + name.encode() + b"\0"
        out += b"\0" * (-len(out) % 4) + data
        out += b"\0" * (-len(out) % 4)
    return out


def initrd(lab, to):
    Path(to).write_bytes(newc([
        ("dev", S_IFDIR | 0o755, (0, 0), b""),
        ("dev/console", S_IFCHR | 0o600, (5, 1), b""),
        ("proc", S_IFDIR | 0o755, (0, 0), b""),
        ("init", S_IFREG | 0o755, (0, 0), Path(lab).read_bytes()),
    ]))


def command(engine, kernel, at, cpus, cmdline):
    if engine == "host":
        return [str(at / "lab")], {}
    if engine.startswith("soft"):
        env = {"SIMEE_X86_KERNEL": str(kernel), "SIMEE_X86_LAB": str(at / "initrd"), "SIMEE_X86_CPUS": str(cpus), "SIMEE_X86_CMDLINE": cmdline}
        return [str(at / engine), "--ignored", "--exact", "--nocapture", "kernel_runs_the_scaling_lab"], env
    if engine == "kvm":
        return [str(at / "x86_boot"), str(kernel), "--initrd", str(at / "initrd"), "--expect", "LAB done", "--timeout", "600",
                "--mem", "1024", "--cpus", str(cpus), "--", *cmdline.split()], {}
    if engine == "qemu":
        return [str(at / "qemu/bin/qemu-system-x86_64"), "-nodefaults", "-no-user-config", "-display", "none", "-M", "pc", "-accel", "tcg,thread=multi",
                "-cpu", QEMU_CPU, "-L", str(at / "qemu/share/qemu"), "-smp", str(cpus), "-m", "1024M", "-kernel", str(kernel),
                "-initrd", str(at / "initrd"), "-append", cmdline, "-no-reboot", "-serial", "stdio", "-monitor", "none"], {}
    sys.exit(f"no engine {engine}")


def counters(text, hz):
    """One vCPU's, from how Rust prints them: numbers by name, and nanoseconds as `<name>_ns`."""
    plain, _, spent = text.partition("spent: ")
    found = {}
    for name, n, ticks in re.findall(r"(\w+): \[(\d+), (\d+)\]", plain):
        found[name] = int(n)
        found[name + "_ticks_ns"] = int(int(ticks) * 1e9 / hz)
    if m := re.search(r"serialized: \[([\d, ]+)\]", plain):
        found["serialized"] = sum(map(int, m[1].split(",")))
    found.update((k, int(v)) for k, v in re.findall(r"(\w+): (\d+)", plain))
    for ms, name, n in re.findall(r"([\d.]+) (\w+) \((\d+)\)", spent):
        found[name] = int(n)
        found[name + "_ns"] = int(float(ms) * 1e6)
    if m := re.search(r"([\d.]+) (?:running or )?not accounted for", spent):
        found["rest_ns"] = int(float(m[1]) * 1e6)
    return found


def once(name, cmd, env, prefix, out):
    """The rates and the counts of one run, by load and workers."""
    rates, counts, hz = {}, {}, 1
    began = time.monotonic()
    with (out / f"{name}.log").open("w") as log:
        run = subprocess.Popen([*prefix, *cmd], stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
                               errors="replace", env={**os.environ, **env})
        done = False
        for line in run.stdout:
            log.write(line)
            if m := re.search(r"LAB rate (\S+) (\d+) ([\d ]+)", line):
                rates[m[1], int(m[2])] = [int(n) for n in m[3].split()]
            elif m := re.search(r"LAB end (\S+) (\d+) (\d+)", line):
                counts.setdefault((m[1], int(m[2])), {})["ops"] = int(m[3])
            elif m := re.search(r"LAB tsc (\d+)", line):
                hz = int(m[1])
            elif m := re.search(r"LAB vcpu \d+ (begin|end) (\S+) (\d+)[ \d]* \| (.*)", line):
                into = counts.setdefault((m[2], int(m[3])), {})
                for k, v in counters(m[4], hz).items():
                    into[k] = into.get(k, 0) + (v if m[1] == "end" else -v)
            done |= "LAB done" in line
            if done and cmd[0].endswith("qemu-system-x86_64"):
                run.kill()
                break
            if time.monotonic() - began > 900:
                run.kill()
                break
        run.wait()
    print(f"{name}: {len(rates)} rates in {time.monotonic() - began:.1f} s{'' if done else ', NOT DONE'}", flush=True)
    return rates, counts


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--rounds", type=int, default=3)
    ap.add_argument("--cpus", type=int, default=4)
    ap.add_argument("--ms", type=int, default=400)
    ap.add_argument("--only", default="")
    ap.add_argument("--workers", default="1,2,4")
    ap.add_argument("--taskset", default="", help="the host's CPUs to stay on")
    ap.add_argument("--title", default="Scaling lab")
    ap.add_argument("--engines", default="")
    ap.add_argument("kernel", type=Path)
    ap.add_argument("dir", type=Path)
    a = ap.parse_args(sys.argv[2:])
    at = a.dir.resolve()
    out = at / "out" / re.sub(r"\W+", "-", a.title.lower())
    out.mkdir(parents=True, exist_ok=True)
    have = [("host", "lab"), ("kvm", "x86_boot"), ("qemu", "qemu/bin/qemu-system-x86_64")]
    engines = [e for e, f in have if (at / f).exists()] + sorted(p.name for p in at.glob("soft*"))
    if a.engines:
        engines = [e for e in engines if e in a.engines.split(",")]
    settings = {"lab_ms": str(a.ms), "lab_workers": a.workers, **({"lab_only": a.only} if a.only else {})}
    cmdline = " ".join([CMDLINE, *(f"{k}={v}" for k, v in settings.items())])
    prefix = ["taskset", "-c", a.taskset] if a.taskset else []
    rates, counts = defaultdict(list), defaultdict(list)
    for n in range(a.rounds):
        for engine in engines if n % 2 == 0 else reversed(engines):
            cmd, env = command(engine, a.kernel.resolve(), at, a.cpus, cmdline)
            if engine == "host":
                env = {**settings, **({"lab_nopin": "1"} if a.taskset else {})}
            got = once(f"{engine}-{n + 1}", cmd, env, prefix, out)
            for key, each in got[0].items():
                # Of one worker: the mean of all, without the one that does something else.
                rates[engine, *key].append(statistics.mean(each[1:] if "-beside-" in key[0] and key[1] > 1 else each))
            for key, each in got[1].items():
                counts[engine, *key].append(each)
    workers = [int(n) for n in a.workers.split(",")]
    loads = list(dict.fromkeys(k[1] for k in rates))
    cpu = re.search(r"Model name:\s*(.*)", subprocess.run(["lscpu"], capture_output=True, text=True).stdout)
    text = [f"## {a.title}: {cpu[1] if cpu else '?'}, {os.cpu_count()} CPUs, {a.cpus} vCPUs" + (f", on host CPUs {a.taskset}" if a.taskset else ""), ""]
    text += ["Nanoseconds an operation for one worker (median of the rounds), and in brackets one worker's rate against that alone.", ""]
    text += ["| load | workers | " + " | ".join(engines) + " |", "|---" * (len(engines) + 2) + "|"]
    for load in loads:
        for n in workers:
            cells = []
            for e in engines:
                got = rates.get((e, load, n))
                one = rates.get((e, load, workers[0]))
                if not got or not statistics.median(got):
                    cells.append("-")
                    continue
                rate = statistics.median(got)
                more = f" ({rate / statistics.median(one):.2f})" if one and statistics.median(one) and n != workers[0] else ""
                cells.append(f"{1e9 / rate:.4g}{more}")
            text.append(f"| {load} | {n} | " + " | ".join(cells) + " |")
    for e in engines:
        if not e.startswith("soft"):
            continue
        names = [k for k in dict.fromkeys(k for key, c in counts.items() if key[0] == e for one in c for k in one) if k != "ops"]
        costs = [k for k in names if k.endswith("_ticks_ns")]
        times = [k for k in names if k.endswith("_ns") and k not in costs]
        plain = [k for k in names if k + "_ns" not in names and k not in costs + times]
        text += ["", f"### {e}: counts for 1,000 operations, and where all vCPUs' time went, % of it (first round)", ""]
        text += ["| load | workers | " + " | ".join(plain + [t[:-3] for t in times] + [c[:-9] + " %" for c in costs]) + " |",
                 "|---" * (2 + len(plain) + len(times) + len(costs)) + "|"]
        for load in loads:
            for n in workers:
                got = counts.get((e, load, n))
                if not got or not got[0].get("ops"):
                    continue
                c, total = got[0], sum(got[0].get(t, 0) for t in times) or 1
                cells = [f"{1000 * c.get(k, 0) / c['ops']:.3g}" for k in plain] + [f"{100 * c.get(t, 0) / total:.1f}" for t in times + costs]
                text.append(f"| {load} | {n} | " + " | ".join(cells) + " |")
    (out / "table.md").write_text("\n".join(text) + "\n")
    print("\n=== TABLE", *text, "=== END", sep="\n", flush=True)


if __name__ == "__main__":
    if sys.argv[1:2] == ["initrd"] and len(sys.argv) == 4:
        initrd(*sys.argv[2:])
    elif sys.argv[1:2] == ["run"]:
        main()
    else:
        sys.exit(__doc__)
