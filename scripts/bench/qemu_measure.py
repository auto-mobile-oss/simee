#!/usr/bin/env python3
"""Measures one booted software-mode Android for scripts/bench/qemu-arms.sh (Linux only).

Prints `<measure>\\t<value>` lines on stdout as it goes, and writes what explains them (the guest's
clock source, interrupts, QEMU's `info jit`) to --facts. A measure that failed prints `failed`,
never a 0. CPU time is read per thread from /proc, so the guest's vCPU threads, the rest of QEMU and
emu (with the renderer's workers) are separate rows.
"""
import argparse
import json
import os
import re
import socket
import subprocess
import sys
import time

TICK = os.sysconf("SC_CLK_TCK") if hasattr(os, "sysconf") else 100
OPS = ["loop", "clock", "syscall", "call-near", "call-far", "call-huge", "load-near", "load-far", "copy", "fp", "simd", "atomic", "fault"]

COHERENCE = ["remap", "smc", "alias", "protect", "cow", "huge", "switch", "tsc"]


def emit(name, value):
    print(f"{name}\t{value}", flush=True)


def children(pid):
    out = []
    for t in os.listdir(f"/proc/{pid}/task"):
        try:
            with open(f"/proc/{pid}/task/{t}/children") as f:
                out += [int(c) for c in f.read().split()]
        except OSError:
            pass
    return out


def qemu_pid(emu):
    for c in children(emu):
        try:
            if "qemu-system" in os.readlink(f"/proc/{c}/exe"):
                return c
        except OSError:
            pass
    sys.exit(f"qemu_measure: no QEMU below pid {emu}")


def threads(pid):
    """{tid: (name, cpu seconds)}"""
    out = {}
    for t in os.listdir(f"/proc/{pid}/task"):
        try:
            with open(f"/proc/{pid}/task/{t}/stat") as f:
                head, tail = f.read().rsplit(")", 1)
        except OSError:
            continue
        v = tail.split()
        out[int(t)] = (head.split("(", 1)[1], (int(v[11]) + int(v[12])) / TICK)
    return out


def split(qemu, emu):
    """CPU seconds so far: (vCPU threads, the rest of QEMU, emu)."""
    q = threads(qemu)
    vcpu = sum(c for n, c in q.values() if n.startswith("CPU "))
    with open(f"/proc/{qemu}/stat") as f:
        v = f.read().rsplit(")", 1)[1].split()
    whole = (int(v[11]) + int(v[12])) / TICK  # threads that ended included
    with open(f"/proc/{emu}/stat") as f:
        v = f.read().rsplit(")", 1)[1].split()
    return vcpu, whole - vcpu, (int(v[11]) + int(v[12])) / TICK


class Device:
    def __init__(self, adb, serial):
        self.base = [adb, "-s", serial]

    def adb(self, *args, timeout=120):
        r = subprocess.run(self.base + list(args), capture_output=True, text=True, timeout=timeout)
        if r.returncode:
            raise RuntimeError(f"adb {' '.join(args)}: exit {r.returncode}: {(r.stderr or r.stdout).strip()[-200:]}")
        return r.stdout.replace("\r", "")

    def shell(self, cmd, timeout=120):
        return self.adb("shell", cmd, timeout=timeout)


def monitor(path, command):
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(20)
    s.connect(path)
    buf = b""
    while b"(qemu) " not in buf:
        buf += s.recv(65536)
    s.sendall(command.encode() + b"\n")
    buf = b""
    while b"(qemu) " not in buf:
        buf += s.recv(65536)
    s.close()
    return buf.decode(errors="replace").replace("\r", "")


def jit(path):
    out = {}
    for line in monitor(path, "info jit").splitlines():
        m = re.match(r"\s*(TB|TLB|gen code size|JMP)([^0-9]*?)\s+(\d+)", line)
        if m:
            out[(m.group(1) + m.group(2)).strip()] = int(m.group(3))
    return out


def interrupts(dev):
    out = {}
    for line in dev.shell("cat /proc/interrupts 2>/dev/null || su 0 cat /proc/interrupts").splitlines()[1:]:
        f = line.split()
        n = [int(x) for x in f[1:] if x.isdigit()]
        if f and n:
            out[" ".join([f[0].rstrip(":")] + [x for x in f[1:] if not x.isdigit()][-1:])] = sum(n)
    return out


def ctxt(dev):
    return int(re.search(r"^ctxt (\d+)", dev.shell("cat /proc/stat 2>/dev/null || su 0 cat /proc/stat"), re.M).group(1))


def pss_mb(*pids):
    kb = 0
    for p in pids:
        with open(f"/proc/{p}/smaps_rollup") as f:
            kb += int(re.search(r"^Pss:\s+(\d+)", f.read(), re.M).group(1))
    return kb // 1024


def gfx(dev, pkg):
    s = dev.shell(f"dumpsys gfxinfo {pkg}")

    def get(p):
        m = re.search(p, s)
        if not m:
            raise RuntimeError(f"no {p!r} in gfxinfo of {pkg}")
        return m.group(1)

    return (int(get(r"Total frames rendered: (\d+)")), get(r"Janky frames: \d+ \(([0-9.]+)%"),
            get(r"50th percentile: (\d+)ms"), get(r"90th percentile: (\d+)ms"))


class Run:
    def __init__(self, a):
        self.a = a
        self.dev = Device(a.adb, a.serial)
        self.qemu = qemu_pid(a.pid)
        self.facts = {}
        self.clock0 = None

    def perf(self, name, seconds):
        """Starts `perf record` over the next `seconds`, when --perf names a directory."""
        if not self.a.perf:
            return None
        out = os.path.join(self.a.perf, f"{name}.data")
        return subprocess.Popen(["sudo", "-n", "perf", "record", "-q", "-e", "cpu-clock", "-F", "499", "-o", out,
                                 "-p", f"{self.qemu},{self.a.pid}", "--", "sleep", str(seconds)],
                                stdout=subprocess.DEVNULL, stderr=sys.stderr)

    def window(self, label, work):
        """Runs `work` and emits the host cores it used, by part. Returns (its result, its seconds)."""
        c0, j0, t0 = split(self.qemu, self.a.pid), jit(self.a.monitor), time.monotonic()
        r = work()
        t = time.monotonic() - t0
        c1, j1 = split(self.qemu, self.a.pid), jit(self.a.monitor)
        parts = [(y - x) / t for x, y in zip(c0, c1)]
        emit(f"{label}: host cores", f"{sum(parts):.3f}")
        emit(f"{label}: vCPU threads, cores", f"{parts[0]:.3f}")
        emit(f"{label}: rest of QEMU, cores", f"{parts[1]:.3f}")
        emit(f"{label}: emu and renderer, cores", f"{parts[2]:.3f}")
        self.facts[label] = {"seconds": round(t, 1), "jit": {k: j1[k] - j0.get(k, 0) for k in j1}, "jit_end": j1}
        return r, t

    def uptime(self):
        """(the host's seconds, the guest's) at about one moment: the quickest of ten reads."""
        best = None
        for _ in range(10):
            t0 = time.monotonic()
            up = float(self.dev.shell("cat /proc/uptime").split()[0])
            t1 = time.monotonic()
            if best is None or t1 - t0 < best[0]:
                best = (t1 - t0, (t0 + t1) / 2, up)
        return best[1:]

    def boot(self):
        self.clock0 = self.uptime()
        v, q, e = split(self.qemu, self.a.pid)
        emit("boot: QEMU CPU, s", f"{v + q:.1f}")
        emit("boot: emu and renderer CPU, s", f"{e:.1f}")

    def idle(self):
        time.sleep(self.a.settle)
        base = "/sys/devices/system/clocksource/clocksource0"
        self.facts["guest"] = {
            "clocksource": self.dev.shell(f"su 0 cat {base}/current_clocksource {base}/available_clocksource 2>&1 || true").splitlines(),
            "cmdline": self.dev.shell("su 0 cat /proc/cmdline 2>&1 || true").strip(),
            "timekeeping": self.dev.shell("su 0 dmesg 2>/dev/null | grep -iE 'tsc|clocksource|hpet|apic timer|sched_clock' | head -40 || true").splitlines(),
            "flags": self.dev.shell("grep -m1 ^flags /proc/cpuinfo || true").strip(),
        }
        i0, x0 = interrupts(self.dev), ctxt(self.dev)
        p = self.perf("idle", self.a.window)
        self.window("idle", lambda: time.sleep(self.a.window))
        if p:
            p.wait()
        i1, x1 = interrupts(self.dev), ctxt(self.dev)
        d = {k: round((i1[k] - i0.get(k, 0)) / self.a.window, 1) for k in i1}
        self.facts["idle"]["interrupts_per_s"] = {k: v for k, v in sorted(d.items(), key=lambda kv: -kv[1]) if v > 0}
        self.facts["idle"]["context_switches_per_s"] = round((x1 - x0) / self.a.window)
        self.facts["idle"]["top"] = self.dev.shell("top -b -n 1 -d 10 -m 12 -o PID,%CPU,TIME+,ARGS || true").splitlines()[-13:]

    def swipes(self, label, pkg, n):
        w, h = map(int, re.search(r"(\d+)x(\d+)\s*$", self.dev.shell("wm size").strip()).groups())
        x, low, high = w // 2, h * 80 // 100, h * 30 // 100
        self.dev.shell(f"dumpsys gfxinfo {pkg} reset >/dev/null")
        cmd = f"for i in $(seq {n}); do input swipe {x} {low} {x} {high} 250; sleep 0.5; input swipe {x} {high} {x} {low} 250; sleep 0.5; done"
        p = self.perf(re.sub(r"\W+", "-", label), 25)
        _, t = self.window(label, lambda: self.dev.shell(cmd, timeout=300))
        frames, janky, p50, p90 = gfx(self.dev, pkg)
        if p:
            p.wait()
        emit(f"{label}: fps", f"{frames / t:.2f}")
        emit(f"{label}: frame time p50, ms", p50)
        emit(f"{label}: frame time p90, ms", p90)
        emit(f"{label}: janky frames, %", janky)
        emit(f"{label}: seconds", f"{t:.1f}")

    def launcher(self):
        home = self.dev.shell("cmd package resolve-activity --brief -c android.intent.category.HOME -a android.intent.action.MAIN")
        pkg = home.strip().splitlines()[-1].split("/")[0]
        self.dev.shell("input keyevent KEYCODE_HOME")
        time.sleep(3)
        self.swipes("launcher swipes", pkg, 8)

    def settings(self):
        times = []
        for _ in range(4):
            s = self.dev.shell("am start -S -W -n com.android.settings/.Settings", timeout=180)
            times.append(int(re.search(r"TotalTime: (\d+)", s).group(1)))
            time.sleep(4)
        # The first start is the coldest the guest gets; it is a fact, not the measure.
        self.facts["app_start_ms"] = times
        emit("app start: Settings, ms", sorted(times[1:])[1])
        self.swipes("settings scroll", "com.android.settings", 6)

    def ops(self):
        for path in (self.a.ops, self.a.pingpong):
            if path:
                self.dev.adb("push", path, "/data/local/tmp/")
        if self.a.ops:
            p = self.perf("ops", 18)
            got = dict(line.split() for line in self.dev.shell("cd /data/local/tmp && ./tcg-ops", timeout=300).splitlines() if line)
            for op in OPS:
                emit(f"guest op: {op}, ns", got.get(op, "failed"))
            if p:
                p.wait()
        if self.a.pingpong:
            for mode in ("proc", "thread"):
                f = self.dev.shell(f"/data/local/tmp/pingpong {mode} 8000 64", timeout=300).split()
                emit(f"guest op: {mode} switch round trip, us", f"{1e6 / float(f[3]):.1f}")
        t = time.monotonic()
        self.dev.shell("i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done")
        emit("guest: 100k shell loop, s", f"{time.monotonic() - t:.2f}")
        t = time.monotonic()
        self.dev.shell("for j in 1 2 3 4; do (dd if=/dev/zero bs=1048576 count=64 2>/dev/null | md5sum >/dev/null) & done; wait")
        emit("guest: 4 x md5 of 64 MiB, s", f"{time.monotonic() - t:.2f}")

    def tap(self):
        """Touch down to the first changed frame, through `simee serve` (crates/sim-api/examples/input_latency.rs)."""
        if not (self.a.latency and self.a.simee):
            return
        self.dev.shell("settings put system pointer_location 1; input keyevent KEYCODE_HOME")
        time.sleep(6)
        sock = os.path.join(os.path.dirname(self.a.monitor), "api.sock")
        serve = subprocess.Popen([self.a.simee, "serve"], env={**os.environ, "SIMEE_SOCKET": sock}, stdout=subprocess.DEVNULL, stderr=sys.stderr)
        try:
            for _ in range(100):
                if os.path.exists(sock):
                    break
                time.sleep(0.1)
            w, h = map(int, re.search(r"(\d+)x(\d+)\s*$", self.dev.shell("wm size").strip()).groups())
            r = subprocess.run([self.a.latency, "--socket", sock, "--device", self.a.avd, "--avd-dir", self.a.avd_dir, "--x", str(w * 2 // 3),
                                "--y", str(h * 5 // 8), "--taps", "20", "--timeout-ms", "5000"], capture_output=True, text=True, timeout=240)
            if r.returncode:
                raise RuntimeError(f"input_latency: {r.stderr.strip()[-300:]}")
            out = json.loads(r.stdout)
            self.facts["tap"] = out
            seen = out["latency"]
            emit("tap to first changed frame p50, ms", f"{seen['median_ms']:.0f}")
            emit("tap to first changed frame p90, ms", f"{seen['p90_ms']:.0f}")
            emit("tap: inputs with no frame in 5 s", seen["missed"])
        finally:
            serve.terminate()
            serve.wait()
            self.dev.shell("settings put system pointer_location 0")

    def stress(self):
        """Address-space churn while every page is checked: a wrong page is a stale translation."""
        if self.a.coherence:
            self.dev.adb("push", self.a.coherence, "/data/local/tmp/")
            out = self.dev.shell("/data/local/tmp/tcg-coherence 3; true", timeout=300).splitlines()
            rows = {f[0]: f for f in (line.split() for line in out) if len(f) == 5 and f[3] == "bad"}
            for test in COHERENCE:
                emit(f"coherence: {test}, wrong answers", rows[test][4] if test in rows else "failed")
            self.facts["coherence"] = out
        if not self.a.mmstress:
            return
        self.dev.adb("push", self.a.mmstress, "/data/local/tmp/")
        f = self.dev.shell(f"/data/local/tmp/mmstress 8 {self.a.stress}", timeout=300).split()
        emit("mmstress: bad pages", f[f.index("bad") + 1])
        emit("mmstress: passes", f[f.index("passes") + 1])

    def end(self):
        if self.clock0:
            # A guest clock calibrated wrong at boot runs fast or slow from then on.
            h, g = (y - x for x, y in zip(self.clock0, self.uptime()))
            self.facts["clock"] = {"host_s": round(h, 3), "guest_s": round(g, 3)}
            emit("guest clock against the host's, parts per million", f"{(g / h - 1) * 1e6:.0f}")
        emit("memory: emu and QEMU PSS, MB", pss_mb(self.qemu, self.a.pid))
        log = self.dev.shell("logcat -d -b crash | grep -E 'Fatal signal|FATAL EXCEPTION|>>> ' | sort | uniq -c || true")
        self.facts["crashes"] = log.splitlines()
        emit("guest crashes logged", self.dev.shell("logcat -d -b crash | grep -cE 'Fatal signal|FATAL EXCEPTION' || true").strip() or "0")
        anr = self.dev.shell("logcat -d -b events | grep -c am_anr || true").strip()
        emit("guest ANRs logged", anr or "0")


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for name in ("adb", "serial", "monitor", "facts", "avd", "avd-dir"):
        p.add_argument(f"--{name}", required=True)
    p.add_argument("--pid", type=int, required=True, help="emu's pid")
    for name in ("ops", "pingpong", "mmstress", "coherence", "latency", "simee", "perf"):
        p.add_argument(f"--{name}")
    p.add_argument("--settle", type=float, default=120)
    p.add_argument("--window", type=float, default=60)
    p.add_argument("--stress", type=int, default=15)
    p.add_argument("--phases", default="boot,idle,launcher,settings,tap,ops,stress,end")
    a = p.parse_args()
    run = Run(a)
    bad = 0
    for phase in a.phases.split(","):
        try:
            getattr(run, phase)()
        except Exception as e:  # one failed phase must not lose the others
            bad += 1
            run.facts[f"{phase}_failed"] = str(e)
            print(f"qemu_measure: {phase}: {e}", file=sys.stderr)
            emit(f"phase failed: {phase}", "failed")
        with open(a.facts, "w") as f:
            json.dump(run.facts, f, indent=1)
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
