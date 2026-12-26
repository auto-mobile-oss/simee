#!/usr/bin/env python3
"""Where a boot's CPU time goes with one vCPU and with several, by the host CPU's own counters. `.github/workflows/x86-split.yml`.

  probe    which events this host counts: exit 3 when it counts none
  tracer   whether this host runs the tracer of the `t` arms
  boot     boots every arm in alternated rounds, and prints one JSON line a guest and then the tables

An arm is `<who>-<vCPUs>` for one guest or `<who>-1x<guests><where>` for guests beside each other that share nothing but the host:
`1x1` has its vCPU's hardware thread to itself and leaves the other thread of that core free, `1x2o` are two on one core, `1x2s` two on
a core each, `1x4` one on each hardware thread. `emu`'s other threads stay off the core that is measured, where there is one.
`log-` arms are of the build that says which guest code is where in the code cache. `pgo-` arms are of the build with a profile
(`x86-pgo.yml`). `kbase-` and `kpgo-` are the builds of `base-` and `pgo-` with the guest on KVM. `shared-` and `own-` are one build, of the setting
`shared`: with one block for code at several addresses, and with `EMU_X86_SHARED=0`, a block for each.
`4p` has each vCPU's thread on a hardware thread of its own, and only those: all other threads go where the host puts them. A `t` at the end
(`4t`, `4pt`) counts no events and traces why vCPUs' threads leave a CPU and where they go on; such boots' seconds don't count.
An `n` at the end (`4n`, `4pn`) counts nothing and traces nothing: counting takes about a tenth of a boot.
With `fetch` in $SPLIT_EVENTS every boot counts what instruction fetch costs, in place of events that take turns.
"""

import bisect
import importlib.util
import json
import os
import re
import shutil
import signal
import statistics
import struct
import subprocess
import sys
import time
from collections import Counter, defaultdict
from pathlib import Path

sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location("bench", Path(__file__).with_name("x86-bench.py"))
bench = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bench)

# Intel's documented names, their codes from Sapphire Rapids on, and how many of them make a sample.
MANY, SOME, FEW = 10_000_019, 1_000_003, 100_003
ALWAYS = {
    "cycles": ("cycles", MANY),
    "instructions": ("instructions", MANY),
    # Cycles, halved while the core's other thread runs too.
    "distributed": ("event=0xec,umask=0x02", MANY),
}
IN_TURN = [
    {"code_l2_miss": ("event=0x24,umask=0x24", SOME), "data_l2_miss": ("event=0x24,umask=0x21", FEW), "store_l2_miss": ("event=0x24,umask=0x22", FEW), "store_stalls": ("event=0xa6,umask=0x40,cmask=0x02", MANY)},
    {"icache_stalls": ("event=0x80,umask=0x04", MANY), "l1d_stalls": ("event=0xa3,umask=0x0c,cmask=0x0c", MANY), "l2_stalls": ("event=0xa3,umask=0x05,cmask=0x05", MANY), "l1i_tag_stalls": ("event=0x83,umask=0x04", MANY)},
    {"itlb_walking": ("event=0x11,umask=0x10,cmask=0x01", SOME), "dtlb_walking": ("event=0x12,umask=0x10,cmask=0x01", SOME), "mispredicted": ("event=0xc5,umask=0x00", SOME), "locked_loads": ("event=0xd0,umask=0x21", SOME)},
    {"order_clears": ("event=0xc3,umask=0x02", FEW), "resteers": ("event=0xad,umask=0x80", MANY), "branches": ("event=0xc4,umask=0x00", MANY), "code_clears": ("event=0xc3,umask=0x04", 10_007)},
]
FETCH = ("code_l2_miss", "icache_stalls", "l1i_tag_stalls", "resteers", "code_clears", "mispredicted")
NAMED = {
    "distributed": "cpu_clk_unhalted.distributed", "code_l2_miss": "l2_rqsts.code_rd_miss", "data_l2_miss": "l2_rqsts.demand_data_rd_miss",
    "store_l2_miss": "l2_rqsts.rfo_miss", "store_stalls": "exe_activity.bound_on_stores", "icache_stalls": "icache_data.stalls",
    "l1d_stalls": "cycle_activity.stalls_l1d_miss", "l2_stalls": "cycle_activity.stalls_l2_miss", "l1i_tag_stalls": "icache_tag.stalls",
    "itlb_walking": "itlb_misses.walk_active", "dtlb_walking": "dtlb_load_misses.walk_active", "mispredicted": "br_misp_retired.all_branches",
    "locked_loads": "mem_inst_retired.lock_loads", "order_clears": "machine_clears.memory_ordering",
    "resteers": "int_misc.clear_resteer_cycles", "branches": "br_inst_retired.all_branches", "code_clears": "machine_clears.smc",
}  # fmt: skip


def event(name, code, period=None):
    more = f",period={period}" if period else ""
    return f"{code}/{more[1:]},name={name}/" if code == name and period else code if code == name else f"cpu/{code}{more},name={name}/"


def counts(events):
    """What a second of this interpreter's own work counts of each."""
    load = [sys.executable, "-I", "-c", "d = {i: str(i) for i in range(200000)}\nfor _ in range(4): s = sum(len(d[i * 7919 % 200000]) for i in range(1000000))"]
    found = {}
    for name, what in events.items():
        said = subprocess.run(["sudo", "perf", "stat", "-x,", "-e", what, "--", *load], capture_output=True, text=True).stderr
        words = next((line.split(",") for line in said.splitlines() if line.count(",") > 3), ["no"])
        found[name] = int(words[0]) if words[0].isdigit() else None
    return found


def probe():
    print(subprocess.run("lscpu | grep -E 'Model name|Thread|Core|L[123]'; perf version; sudo dmesg | grep -i perf", shell=True, capture_output=True, text=True).stdout)
    all_of = {**ALWAYS, **{k: v for part in IN_TURN for k, v in part.items()}}
    raw = counts({name: event(name, code) for name, (code, _) in all_of.items()})
    named = counts({name: what for name, what in NAMED.items()})
    for name in all_of:
        print(f"{name:14} by code {raw[name]}  by name {named.get(name)}")
    if not raw["cycles"] or not raw["instructions"]:
        print("this host counts nothing")
        Path("events.json").write_text("[]")
        sys.exit(3)
    # More events than counters take turns, and then samples are missing.
    fetch = [name for name in FETCH if raw[name] is not None]
    while True:
        what = [x for name in [*ALWAYS, *fetch] for x in ("-e", event(name, all_of[name][0]))]
        said = subprocess.run(["sudo", "perf", "stat", "-a", "-x,", *what, "--", "sleep", "1"], capture_output=True, text=True).stderr
        shares = {line.split(",")[2]: line.split(",")[4] for line in said.splitlines() if line.count(",") > 4}
        print(f"counted together, percent of the time: {shares}")
        if shares and all(v and float(v) > 99 for v in shares.values()):
            break
        if not fetch:
            sys.exit("not even three events count together")
        fetch.pop()
    Path("events.json").write_text(json.dumps([name for name, n in raw.items() if n is not None and (name not in FETCH or name in fetch)]))


def tree(pid):
    """The process and all below it."""
    found, look = [], [pid]
    while look:
        pid = look.pop()
        found.append(pid)
        for task in Path(f"/proc/{pid}/task").glob("*"):
            try:
                look += map(int, (task / "children").read_text().split())
            except OSError:
                pass
    return found


VCPU = re.compile(r"vcpu|CPU \d+")
# What `emu` says of the guest's CPU, on simee's own board.
ON_KVM = "emu: guest CPU on KVM, on simee's own x86 board"
ON_SOFT = "emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board"
# KVM boots may be this much slower with the profile, at the median.
KVM_LIMIT = 0.3


def kvm_vcpus(pid):
    """How many of KVM's vCPUs the process has open."""
    found = 0
    for fd in Path(f"/proc/{pid}/fd").glob("*"):
        try:
            found += "kvm-vcpu" in os.readlink(fd)
        except OSError:
            pass
    return found


def wrong_cpu(who, vcpus, said, held):
    """Why a boot wasn't on its arm's CPU, by `emu`'s own lines and by the vCPUs of KVM's that it held; None when it was."""
    kvm = who in ("kbase", "kpgo")
    if said != [ON_KVM if kvm else ON_SOFT]:
        return f"emu said {said}"
    if held != (vcpus if kvm else 0):
        return f"emu held {held} of KVM's vCPUs"
    return None


def kvm_verdict(rows, rounds):
    """The arms on KVM side by side: the lines to print, and whether each has all its boots. Round 0 is the warm-up."""
    lines, whole = [], True
    for vcpus in sorted({r["arm"].split("-")[1] for r in rows if r["arm"].startswith("k")}):
        middle = {}
        for who in ("kbase", "kpgo"):
            of = [r for r in rows if r["arm"] == f"{who}-{vcpus}"]
            took = [r["seconds"] for r in of if r["round"] > 0 and not r["failed"]]
            lines.append(f"KVM {who}-{vcpus}: {sum(r['on kvm'] for r in of)} of {len(of)} boots ran on KVM; seconds {took}")
            whole = whole and len(took) == rounds and all(r["on kvm"] for r in of)
            middle[who] = statistics.median(took) if took else None
        if None not in middle.values():
            slower = round(middle["kpgo"] - middle["kbase"], 3)
            passed = "no verdict, boots are missing or ran elsewhere;" if not whole else "within" if slower <= KVM_LIMIT else "OVER"
            lines.append(f"KVM {vcpus}: median {middle['kbase']:.2f} s plain, {middle['kpgo']:.2f} s with the profile, {slower:+.2f} s: {passed} the limit of +{KVM_LIMIT} s")
    return lines, whole


def threads(pid):
    """Of the guest's processes, each thread's name and the seconds it ran and waited for a CPU."""
    found = {}
    for process in tree(pid):
        for task in Path(f"/proc/{process}/task").glob("*"):
            try:
                ran, waited, _ = map(int, (task / "schedstat").read_text().split())
                found[int(task.name)] = ((task / "comm").read_text().strip(), ran / 1e9, waited / 1e9)
            except (OSError, ValueError):
                pass
    return found


def switches(pid):
    """Of each vCPU's thread: how often it slept, was pushed aside, and moved to another CPU."""
    found = {}
    for process in tree(pid):
        for task in Path(f"/proc/{process}/task").glob("*"):
            try:
                comm = (task / "comm").read_text().strip()
                if VCPU.match(comm):
                    status = dict(re.findall(r"(?m)^(\w+_ctxt_switches):\s+(\d+)", (task / "status").read_text()))
                    moves = re.search(r"se\.nr_migrations\s*:\s*(\d+)", (task / "sched").read_text()) if (task / "sched").exists() else None
                    cpus = sorted(os.sched_getaffinity(int(task.name)))
                    found[comm] = {"slept": int(status["voluntary_ctxt_switches"]), "pushed": int(status["nonvoluntary_ctxt_switches"]), "moved": moves and int(moves[1]), "cpus": cpus}
            except (OSError, KeyError):
                pass
    return found


def hold(pid, pins):
    """Each vCPU's thread to its hardware thread. A thread that one of them started has its pin too: gives it back all CPUs.
    How many vCPUs have a pin, and the names of the others."""
    held, freed = 0, []
    for tid, (comm, *_) in threads(pid).items():
        try:
            if VCPU.match(comm):
                os.sched_setaffinity(tid, {pins[int(re.search(r"\d+", comm)[0])]})
                held += 1
            elif len(os.sched_getaffinity(tid)) == 1:
                os.sched_setaffinity(tid, range(os.cpu_count()))
                freed.append(comm)
        except OSError:
            pass
    return held, freed


# Why a vCPU's thread left its CPU: the futex operation it slept in, 1000 when it could have gone on, 1001 for any other sleep. Then the
# futex's address, and where it went on: 0 on the same hardware thread, 1 on the core's other one, 2 on another core.
TRACE = """
BEGIN { CORES }
tracepoint:syscalls:sys_enter_futex /strncmp(comm, "vcpu", 4) == 0 || strncmp(comm, "CPU ", 4) == 0/ {
  @op[(uint64)tid] = (uint64)(args->op & 127) + 1; @word[(uint64)tid] = (uint64)args->uaddr;
  if (((args->op & 127) == 0 || (args->op & 127) == 9) && @seen[(uint64)args->uaddr] == 0) {
    @seen[(uint64)args->uaddr] = 1; @stack[(uint64)args->uaddr] = ustack(10);
  }
}
tracepoint:syscalls:sys_exit_futex /@op[(uint64)tid]/ { delete(@op[(uint64)tid]); delete(@word[(uint64)tid]); }
tracepoint:sched:sched_switch /strncmp(args->prev_comm, "vcpu", 4) == 0 || strncmp(args->prev_comm, "CPU ", 4) == 0/ {
  $t = (uint64)args->prev_pid;
  @off[$t] = nsecs; @cpu[$t] = (uint64)cpu;
  if ((args->prev_state & 255) == 0) {
    @why[$t] = (uint64)1000; @at[$t] = (uint64)0; @by[args->next_comm] = count(); @pusher[$t] = args->next_comm;
  } else if (@op[$t] != 0) {
    @why[$t] = @op[$t] - 1; @at[$t] = @word[$t];
  } else {
    @why[$t] = (uint64)1001; @at[$t] = (uint64)0;
  }
}
tracepoint:sched:sched_switch /@off[(uint64)args->next_pid]/ {
  $t = (uint64)args->next_pid;
  $where = (uint64)2;
  if (@cpu[$t] == (uint64)cpu) { $where = (uint64)0; } else if (@core[@cpu[$t]] == @core[(uint64)cpu]) { $where = (uint64)1; }
  @n[@why[$t], @at[$t], $where] = count();
  @ns[@why[$t], @at[$t], $where] = sum(nsecs - @off[$t]);
  if (@why[$t] == 1000) { @byns[@pusher[$t]] = sum(nsecs - @off[$t]); }
  delete(@off[$t]);
}
END { clear(@op); clear(@word); clear(@seen); clear(@off); clear(@cpu); clear(@why); clear(@at); clear(@pusher); clear(@core); }
"""


class Tracer:
    def __init__(self, out):
        self.out = out
        script = out.with_suffix(".bt")
        script.write_text(TRACE.replace("CORES", " ".join(f"@core[(uint64){cpu}] = (uint64){n};" for n, of in enumerate(cores()) for cpu in of)))
        with out.open("wb") as to:
            self.run = subprocess.Popen(["sudo", "BPFTRACE_MAX_MAP_KEYS=65536", "bpftrace", "-f", "json", str(script)], stdout=to, stderr=subprocess.STDOUT)
        began = time.monotonic()
        while b"attached_probes" not in out.read_bytes():
            if self.run.poll() is not None or time.monotonic() - began > 60:
                sys.exit(f"the tracer doesn't run: {out.read_text(errors='replace')[:3000]}")
            time.sleep(0.2)

    def stop(self):
        """Its maps. The guest must still run, for the names in the stacks."""
        subprocess.run(["sudo", "pkill", "-INT", "-x", "bpftrace"], check=False)
        self.run.wait(120)
        maps = {}
        for line in self.out.read_text(errors="replace").splitlines():
            try:
                got = json.loads(line)
            except ValueError:
                print(f"bpftrace: {line[:300]}", flush=True)
                continue
            if got.get("type") in ("map", "stats"):
                maps.update(got["data"])
            elif got.get("type") == "lost_events":
                print(f"bpftrace: {line[:300]}", flush=True)
        busiest = Counter()
        for key, times in maps.get("@n", {}).items():
            busiest[key.split(",")[1]] += times
        # The stacks of the futexes that matter.
        stacks = {at: text for at, text in maps.get("@stack", {}).items() if at in dict(busiest.most_common(25))}
        return {"n": maps.get("@n", {}), "ns": maps.get("@ns", {}), "by": maps.get("@by", {}), "byns": maps.get("@byns", {}), "stacks": stacks}


def cores():
    """The hardware threads of each core."""
    found = []
    for cpu in sorted(Path("/sys/devices/system/cpu").glob("cpu[0-9]*"), key=lambda c: int(c.name[3:])):
        ids = sorted(int(n) for part in (cpu / "topology/thread_siblings_list").read_text().strip().split(",") for n in expand(part))
        if ids not in found:
            found.append(ids)
    return found


def expand(part):
    first, _, last = part.partition("-")
    return range(int(first), int(last or first) + 1)


def region(who, comm, dso, symbol):
    """`guest`: translated code. The rest is what `emu` or QEMU does for it, and the host's kernel."""
    if not VCPU.match(comm):
        return "other threads"
    if "kernel" in dso or "[k" in dso:
        return "host kernel"
    if who == "qemu":
        return "qemu itself" if re.search(r"/qemu-system|\.so\b|\[vdso", dso) else "guest"
    return bench.group(dso.rsplit("/", 1)[-1], symbol).replace("guest code", "guest")


SAMPLE = re.compile(r"^\s*(.*?)\s+(\d+)/(\d+)\s+\[(\d+)\]\s+(\d+\.\d+):\s+(\d+)\s+([\w:.]+?):?\s+([0-9a-f]+)\s+(.*?)\s+\(([^()]*(?:\([^()]*\))?[^()]*)\)\s*$")


class Split(bench.Bench):
    def run(self):
        self.first()
        self.counted = json.loads(Path("events.json").read_text())
        self.cores = cores()
        self.model = re.search(r"model name\s*:\s*(.*)", Path("/proc/cpuinfo").read_text())[1]
        assert len(self.cores) == 2 and all(len(c) == 2 for c in self.cores), self.cores
        self.rows = []
        arms = os.environ["SPLIT_ARMS"].split()
        if os.environ.get("SPLIT_WARM"):
            # Round 0 is there to be thrown away.
            self.one(arms[0], -1)
        for n in range(int(os.environ["SPLIT_ROUNDS"])):
            for arm in arms if n % 2 == 0 else reversed(arms):
                if arm.startswith("qemu") and n >= int(os.environ["SPLIT_QEMU_ROUNDS"]):
                    continue
                if (arm.startswith("log") or arm.endswith("t")) and n >= 2:
                    continue
                self.one(arm, n)
        (self.out / "rows.json").write_text(json.dumps(self.rows))
        for path in Path("out").glob("*.data"):
            path.unlink()
        lines, whole = kvm_verdict(self.rows, int(os.environ["SPLIT_ROUNDS"]))
        print("\n".join(lines), flush=True)
        if not whole:
            sys.exit(1)

    def disk(self, i):
        """A disk of its own for guest `i`."""
        name = "bench" if i == 0 else f"bench{i}"
        home = self.avd.parent
        shutil.rmtree(home / f"{name}.avd", ignore_errors=True)
        subprocess.run(["cp", "-a", "--sparse=always", self.kept, home / f"{name}.avd"], check=True)
        if i:
            (home / f"{name}.ini").write_text((home / "bench.ini").read_text().replace("bench.avd", f"{name}.avd"))
        return name

    def one(self, arm, n):
        who, what = arm.split("-")
        several = re.fullmatch(r"1x(\d)([os]?)", what)
        alone = re.fullmatch(r"(\d)(p?)([tn]?)", what)
        guests, vcpus = (int(several[1]), 1) if several else (1, int(alone[1]))
        apart, traced = bool(alone and alone[2]), bool(alone and alone[3] == "t")
        avds = [self.disk(i) for i in range(guests)]
        # With $SPLIT_WARM the files stay in the host's memory: a hosted runner's disk varies more than what is measured.
        warm = os.environ.get("SPLIT_WARM")
        subprocess.run("sync" if warm else "sync; echo 3 | sudo tee /proc/sys/vm/drop_caches > /dev/null", shell=True, check=True)
        (a, b), rest = self.cores[0], self.cores[1]
        pins, others = {("1", ""): ([a], rest), ("2", "o"): ([a, b], rest), ("2", "s"): ([a, rest[0]], None), ("4", ""): ([a, rest[0], b, rest[1]], None)}[(several[1], several[2])] if several else ([], None)
        env = {"EMU_X86_BOARD": "qemu"} if who == "qemu" else {"EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64", "EMU_X86_CPU": "kvm" if who in ("kbase", "kpgo") else "soft"}
        if who == "own":
            env["EMU_X86_SHARED"] = "0"
        turn = {k: v for k, v in IN_TURN[n % len(IN_TURN)].items() if k in self.counted}
        chosen = {**{k: v for k, v in ALWAYS.items() if k in self.counted}, **turn}
        if os.environ.get("SPLIT_EVENTS") == "fetch":
            every = {k: v for part in IN_TURN for k, v in part.items()}
            chosen = {**{k: v for k, v in ALWAYS.items() if k in self.counted}, **{k: every[k] for k in FETCH if k in self.counted}}
        if alone and alone[3]:
            chosen = {}
        if who == "log":
            chosen = {"cycles": ("cycles", SOME), "instructions": ("instructions", MANY), "code_l2_miss": (IN_TURN[0]["code_l2_miss"][0], FEW)}
        events = [event(k, *v) for k, v in chosen.items()]
        name = f"{arm}-{n + 1}"
        data = self.out / f"{name}.data"
        perf = tracer = None
        if events:
            perf = subprocess.Popen(["sudo", "perf", "record", "-q", "-a", "-k", "mono", "-m", "4M", *(x for e in events for x in ("-e", e)), "-o", str(data)], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        if traced:
            tracer = Tracer(self.out / f"{name}.trace")
        time.sleep(1.5)
        runs = []
        for i, avd in enumerate(avds):
            cmd = ["taskset", "-c", ",".join(map(str, others))] if others else []
            cmd += [f"bins/{ {'log': 'log', 'shared': 'shared', 'own': 'shared', 'pgo': 'pgo', 'kpgo': 'pgo'}.get(who, 'a') }/timed", "-avd", avd, "-port", str(5554 + 2 * i), "-cores", str(vcpus), "-no-audio", "-verbose", "-show-kernel"]
            cmd += ["-accel", "off"] if who == "qemu" else []
            more = {"EMU_X86_LOG": str(self.out / f"{name}.blocks")} if who == "log" else {}
            log = self.out / f"{name}.{i}.log"
            runs.append({"began": time.monotonic(), "log": log, "run": subprocess.Popen(cmd, stdout=log.open("wb"), stderr=subprocess.STDOUT, env={**os.environ, **env, **more})})
        began = time.monotonic()
        pinned = [False] * guests
        # Each vCPU to its own hardware thread: the first two have a core each.
        single, held, freed, looked = [a, self.cores[1][0], b, self.cores[1][1]], 0, Counter(), 0.0
        while time.monotonic() - began < bench.TIMEOUT * 2 and not all("done" in r for r in runs):
            for i, r in enumerate(runs):
                if pins and not pinned[i]:
                    for tid in [t for t, (comm, *_) in threads(r["run"].pid).items() if VCPU.match(comm)]:
                        os.sched_setaffinity(tid, {pins[i]})
                        pinned[i] = True
                # In the first seconds often, since they start at once; then once a second, for threads that a vCPU's thread starts.
                if apart and "done" not in r and time.monotonic() - looked > (0.0 if held < vcpus else 1.0):
                    held, names = hold(r["run"].pid, single)
                    freed.update(names)
                    looked = time.monotonic()
                if "done" not in r and (bench.COMPLETED in r["log"].read_bytes() or r["run"].poll() is not None):
                    r["done"], r["threads"], r["pids"] = time.monotonic(), threads(r["run"].pid), tree(r["run"].pid)
                    r["failed"] = r["run"].poll() is not None
                    r["switches"] = switches(r["run"].pid)
                    r["kvm vcpus"] = kvm_vcpus(r["run"].pid)
            time.sleep(0.1)
        for r in runs:
            if "done" not in r:
                print(f"{arm} {n + 1}: not booted in {bench.TIMEOUT * 2} s", flush=True)
                r.update(done=time.monotonic(), failed=True, threads=threads(r["run"].pid), pids=tree(r["run"].pid), switches=switches(r["run"].pid), **{"kvm vcpus": kvm_vcpus(r["run"].pid)})
        said, trace = "", tracer.stop() if tracer else None
        if perf:
            subprocess.run(["sudo", "pkill", "-INT", "-x", "perf"], check=False)
            said = perf.communicate(timeout=60)[1].decode(errors="replace")
        if apart and not runs[0].get("failed") and sorted(c for v in runs[0]["switches"].values() for c in v["cpus"]) != sorted(single[:vcpus]):
            sys.exit(f"{arm}: the vCPUs aren't where they belong: {runs[0]['switches']}")
        maps, symbols = "", ""
        for i, r in enumerate(runs):
            adb = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", f"emulator-{5554 + 2 * i}", "shell"]
            try:
                r["stat"] = subprocess.run([*adb, "head -1 /proc/stat; uptime"], capture_output=True, text=True, timeout=60).stdout.split("\n")
                if who == "log":
                    symbols = subprocess.run([*adb, "su 0 sh -c 'echo 0 > /proc/sys/kernel/kptr_restrict; cat /proc/kallsyms'"], capture_output=True, text=True, timeout=120).stdout
            except subprocess.TimeoutExpired:
                r["stat"] = []
        if who == "log":
            maps = Path(f"/proc/{runs[0]['run'].pid}/maps").read_text()
        for r in runs:
            for pid in reversed(tree(r["run"].pid)) if r["run"].poll() is None else []:
                try:
                    os.kill(pid, signal.SIGINT if pid == r["run"].pid else 0)
                except OSError:
                    pass
        for r in runs:
            try:
                r["run"].wait(20)
            except subprocess.TimeoutExpired:
                for pid in tree(r["run"].pid):
                    subprocess.run(["kill", "-9", str(pid)], check=False)
        subprocess.run(["pkill", "-9", "-f", "qemu-system-x86_64"], check=False)
        blocks = Blocks(self.out / f"{name}.blocks", maps, symbols) if who == "log" else None
        self.read(arm, n, who, runs, data if perf else None, blocks, said, {"trace": trace, "freed": dict(freed)})
        subprocess.run(["sudo", "rm", "-f", str(data)], check=False)
        for i in range(1, guests):
            shutil.rmtree(self.avd.parent / f"bench{i}.avd", ignore_errors=True)

    def read(self, arm, n, who, runs, data, blocks, said, more):
        whose = {pid: i for i, r in enumerate(runs) for pid in r.get("pids", [])}
        total = [defaultdict(Counter) for _ in runs]
        functions, symbols, places = defaultdict(Counter), defaultdict(Counter), defaultdict(list)
        idle, files, bad, lines = Counter(), Counter(), 0, 0
        what = ["sudo", "perf", "script", "-i", str(data), "-F", "comm,pid,tid,cpu,time,period,event,ip,sym,dso"] if data else ["true"]
        script = subprocess.Popen(what, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, errors="replace")
        for line in script.stdout:
            m = SAMPLE.match(line)
            lines += 1
            if not m:
                bad += 1
                if bad < 4:
                    print(f"not understood: {line.rstrip()[:200]}", flush=True)
                continue
            comm, pid, tid, cpu, at, period, what, ip, symbol, dso = m.groups()
            i = whose.get(int(pid))
            if i is None:
                idle[what] += int(period)
                continue
            if float(at) > runs[i]["done"]:
                continue
            where = region(who, comm, dso, symbol)
            if what == "cycles" and VCPU.match(comm):
                files[dso] += int(period)
            total[i][where][what] += int(period)
            if where != "guest" and VCPU.match(comm):
                symbols[f"{where}: {symbol[:120]}"][what] += int(period)
            if blocks and where == "guest":
                functions[blocks.name(float(at), int(ip, 16))][what] += int(period)
                if what in ("cycles", "code_l2_miss") and (found := blocks.find(float(at), int(ip, 16))):
                    # When, which core, which thread of the guest's, the copy, the guest's place, whether it is the user's.
                    core = next(n for n, c in enumerate(self.cores) if int(cpu) in c)
                    places[what].append((float(at), core, int(tid), (found[0], found[3]), found[2], not found[1] >> 63))
        script.wait()
        for i, r in enumerate(runs):
            vcpu = [v for v in r["threads"].values() if VCPU.match(v[0])]
            rest = defaultdict(lambda: [0.0, 0.0])
            for comm, ran, waited in r["threads"].values():
                if not VCPU.match(comm):
                    rest[comm][0] += ran
                    rest[comm][1] += waited
            log = r["log"].read_text(errors="replace")
            renderer = re.search(r"(?m)^emu: gfxstream renderer from .*$", log)
            row = {
                "arm": arm, "round": n + 1, "guest": i, "seconds": round(r["done"] - r["began"], 2), "failed": r["failed"],
                "ran": round(sum(v[1] for v in vcpu), 2), "waited": round(sum(v[2] for v in vcpu), 2),
                "others ran": round(sum(v[1] for v in r["threads"].values()) - sum(v[1] for v in vcpu), 2),
                "other threads": {k: [round(x, 2) for x in v] for k, v in sorted(rest.items(), key=lambda kv: -kv[1][0])[:25]},
                "switches": r["switches"], **more, "renderer": renderer and renderer[0], "cpu": self.model,
                "stat": r.get("stat"), "regions": {k: {e: round(c / 1e9, 4) for e, c in v.items()} for k, v in total[i].items()},
            }  # fmt: skip
            if who != "qemu":
                on = re.findall(r"(?m)^emu: guest CPU .*$", log)
                wrong = wrong_cpu(who, int(arm.split("-")[1][0]), on, r["kvm vcpus"])
                row["guest cpu"], row["kvm vcpus"], row["on kvm"] = on, r["kvm vcpus"], on == [ON_KVM] and not wrong
                print(f"CPU {arm} {n + 1}: {on}, holds {r['kvm vcpus']} of KVM's vCPUs", flush=True)
                if wrong and not r["failed"]:
                    sys.exit(f"{arm} {n + 1} ran on another CPU than its own: {wrong}")
            if not r["failed"] and (not renderer or "passed over" in renderer[0] or "simee's gfxstream release" not in renderer[0]):
                sys.exit(f"{arm} ran with another renderer than its own: {renderer and renderer[0][:400]}")
            spent = re.findall(r"vcpu\d+ Counters \{(.*?)\}", r["log"].read_text(errors="replace"))
            row["counters"] = [dict(re.findall(r"(\w+): (\d+)", c)) for c in spent]
            row["spent"] = re.findall(r"(?m)^.*vCPUs?.*(?:lock|grace|serialize).*$", r["log"].read_text(errors="replace"))[:12]
            if blocks:
                row["functions"] = {k: {e: round(c / 1e9, 4) for e, c in v.items()} for k, v in sorted(functions.items(), key=lambda kv: -kv[1]["cycles"])[:4000]}
                row["blocks"] = blocks.about()
                row["shared"] = {what: shared(of) for what, of in places.items()}
            row["symbols"] = {k: {e: round(c / 1e9, 4) for e, c in v.items()} for k, v in sorted(symbols.items(), key=lambda kv: -kv[1]["cycles"])[:250]}
            self.rows.append(row)
            print("ROW " + json.dumps(row), flush=True)
        print(f"{arm} {n + 1}: vCPUs' cycles by file { {k: round(c / 1e9, 1) for k, c in files.most_common(6)} }", flush=True)
        print(f"{arm} {n + 1}: {lines} samples, {bad} not understood, elsewhere {dict(idle)}, {said.strip()[-200:]}", flush=True)
        (self.out / "rows.json").write_text(json.dumps(self.rows))


def shared(samples):
    """Of all pairs of samples within a window of time: how many are of one copy of a block, and how many of two copies of one place in the
    guest's memory. For the user's code and the kernel's, on one core by two threads, on two cores, and by one thread."""
    found = {}
    for window in (0.002, 0.02):
        n = Counter()
        bins = defaultdict(list)
        for sample in samples:
            bins[int(sample[0] / window)].append(sample)
        for of in bins.values():
            for i, (_, core, tid, copy, place, user) in enumerate(of):
                for _, core2, tid2, copy2, place2, user2 in of[i + 1 :]:
                    how = "one thread" if tid == tid2 else "one core" if core == core2 else "two cores"
                    n[how, "pairs"] += 1
                    if place == place2:
                        n[how, ("user" if user else "kernel") + (", one copy" if copy == copy2 else ", two copies")] += 1
        found[str(window)] = {", ".join(k): v for k, v in sorted(n.items())}
    return {"samples": len(samples), **found}


class Blocks:
    """Which guest code was at a place of the code cache at a time."""

    def __init__(self, path, maps, symbols):
        raw = path.read_bytes()
        self.at = defaultdict(list)
        self.records = list(struct.iter_unpack("<QQQIIII", raw[: len(raw) // 40 * 40]))
        path.unlink()
        # By 4 KiB of the cache: when each block was stored.
        for n, (when, _, _, at, _, _, _) in enumerate(self.records):
            self.at[at >> 12].append((at, when, n))
        for of in self.at.values():
            of.sort()
        runs = [re.match(r"([0-9a-f]+)-([0-9a-f]+) (\S+) ([0-9a-f]+)", line) for line in maps.splitlines() if "simee-code" in line]
        self.base = [(int(m[1], 16), int(m[2], 16), int(m[4], 16)) for m in runs if "x" in m[3]]
        named = sorted((int(a, 16), s) for a, t, s in re.findall(r"(?m)^([0-9a-f]{16}) (\w) (\S+)", symbols) if t in "tTwW")
        self.starts, self.names = [a for a, _ in named], [s for _, s in named]
        print(f"blocks {len(self.records)}, code at {self.base}, kernel symbols {len(named)}", flush=True)

    def about(self):
        places = Counter((pc, physical) for _, pc, physical, *_ in self.records)
        return {
            "made": len(self.records), "different": len(places), "different physical": len({p for _, p in places}),
            "kernel": sum(1 for r in self.records if r[1] >> 63), "host bytes": sum(r[4] for r in self.records), "guest bytes": sum(r[5] for r in self.records),
        }  # fmt: skip

    def find(self, when, ip):
        place = next((ip - low + offset for low, high, offset in self.base if low <= ip < high), None)
        if place is None:
            return None
        best = None
        # A block is 266 bytes on average and can begin on the page before.
        for page in (place >> 12, (place >> 12) - 1):
            of = self.at.get(page, [])
            for at, stored, n in reversed(of[: bisect.bisect_right(of, (place, 1 << 63, 0))]):
                if place - at > 8192:
                    break
                record = self.records[n]
                if at + record[4] > place and stored <= when * 1e9 and (best is None or stored > best[0]):
                    best = (stored, record)
        return best and best[1]

    def name(self, when, ip):
        record = self.find(when, ip)
        if record is None:
            return "?"
        pc = record[1]
        if not pc >> 63:
            return "user"
        n = bisect.bisect_right(self.starts, pc) - 1
        return "k " + self.names[n] if n >= 0 else "k ?"


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["probe"]:
            probe()
        case ["tracer"]:
            tracer = Tracer(Path("tracer.json"))
            time.sleep(1)
            print(json.dumps(tracer.stop())[:2000])
        case ["boot"]:
            Split().run()
        case _:
            sys.exit(__doc__)
