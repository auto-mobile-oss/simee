#!/usr/bin/env python3
"""The boot benchmark of `.github/workflows/x86-bench.yml`, whose header says how to start it.

  plan            the settings in $MESSAGE, checked, as job outputs
  count <tree>    puts counters into a source tree, for a build that is never timed
  boot            boots every arm in alternated rounds and prints one table
"""

import json
import os
import re
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import time
from collections import Counter
from datetime import datetime
from pathlib import Path

DEFAULTS = {
    "refs": "",
    "rounds": "3",
    "until": "zygote",
    "cpu": "soft",
    "with": "work/4830-seam",
    "references": "qemu qemu4",
    "counts": "yes",
    "cores": "1",
    "details": "1",
}
REF = re.compile(r"[A-Za-z0-9][A-Za-z0-9._/-]*")
# A reference, and its vCPUs: one without a number.
# After the number, where the whole of `emu` may run: `o` on one core's two threads, `s` on the first thread of each core.
# `h`: with large pages wherever the host can, which it is told as its administrator. `n`: with `-thp off`.
REFERENCE = re.compile(r"(qemu|kvm)([1-9]\d?[os]?[hn]?)?")
INIT = b"init: starting service 'zygote'..."
ZYGOTE = b"START com.android.internal.os.ZygoteInit"
# A line that init writes to the kernel's log, and logcat's stream with the wall clock.
BOTH = r"Parsing file /system/etc/init/logcatd\.rc"
COMPLETED = b"emu: boot completed in"
NAMES = {"init": "init starts zygote", "zygote": "zygote", "completed": "completed"}
HERTZ = 499
TIMEOUT = 420


def settings(message):
    found = dict(DEFAULTS)
    for line in message.splitlines():
        key, colon, value = line.partition(":")
        if colon and key.strip() in DEFAULTS:
            found[key.strip()] = value.strip()
    refs = found["refs"].split()
    if not 1 <= len(refs) <= 6:
        sys.exit("refs: name one to six branches or commits")
    for ref in [*refs, *found["with"].split()]:
        if not REF.fullmatch(ref) or ".." in ref:
            sys.exit(f"not a branch or commit: {ref!r}")
    if found["until"] not in ("zygote", "completed") or found["cpu"] not in ("soft", "kvm"):
        sys.exit("until: zygote or completed; cpu: soft or kvm")
    if not found["rounds"].isdigit() or not 1 <= int(found["rounds"]) <= 20:
        sys.exit("rounds: 1 to 20")
    if found["references"] != "none" and not all(REFERENCE.fullmatch(r) for r in found["references"].split()):
        sys.exit("references: qemu or kvm, each with a number of vCPUs or none for one, as in qemu4; or none")
    cores = found["cores"].split()
    if not cores or len(set(cores)) != len(cores) or not all(re.fullmatch(r"[1-9]\d?[os]?[hn]?", c) for c in cores):
        sys.exit("cores: one or more numbers of vCPUs, 1 to 99")
    if not re.fullmatch(r"[1-9]", found["details"]):
        sys.exit("details: 1 to 9")
    if found["counts"] not in ("yes", "no", "profile", "waits"):
        sys.exit("counts: yes, no, profile or waits")
    return found


def git(*args):
    return subprocess.run(["git", *args], capture_output=True, text=True)


def commit(ref):
    for name in (f"refs/remotes/origin/{ref}", ref):
        got = git("rev-parse", "--verify", "--quiet", f"{name}^{{commit}}")
        if got.returncode == 0:
            return got.stdout.strip()
    sys.exit(f"origin has no {ref}")


def plan():
    found = settings(os.environ["MESSAGE"])
    seam = commit(found["with"]) if found["cpu"] == "soft" and found["with"] else ""
    arms = []
    for n, ref in enumerate(found["refs"].split()):
        sha = commit(ref)
        has = git("cat-file", "-e", f"{sha}:crates/emu-vmm/src/hv/soft_x86.rs").returncode == 0
        arms.append({"name": "abcdef"[n], "ref": ref, "sha": sha, "merge": "" if has else seam})
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        out.write(f"arms={json.dumps(arms)}\nsettings={json.dumps(found)}\n")
    print(json.dumps({"arms": arms, "settings": found}, indent=2))


RAN = """//! TEMPORARY, the benchmark's: how often each opcode was interpreted.
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub static FORMS: [AtomicU64; 8192] = [const { AtomicU64::new(0) }; 8192];

pub fn ran(insn: &emu_x86dec::Insn) {
    FORMS[insn.form() as usize].fetch_add(1, Relaxed);
}
"""
MADE = """//! TEMPORARY, the benchmark's: which places blocks were made for, and what was interpreted.
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::Ordering::Relaxed;

static PLACES: Mutex<Option<HashMap<(u64, String), u64>>> = Mutex::new(None);

pub fn made(at: u64, mode: String) {
    *PLACES.lock().expect("places").get_or_insert_default().entry((at, mode)).or_default() += 1;
}

pub fn print() {
    if let Some(places) = PLACES.lock().expect("places").take() {
        eprintln!("bench: made {} places {}", places.values().sum::<u64>(), places.len());
    }
    for (form, n) in emu_x86interp::bench::FORMS.iter().enumerate() {
        let n = n.swap(0, Relaxed);
        if n > 0 {
            eprintln!("bench: ran {n} {:?}", emu_x86dec::Form::try_from(form).expect("a form"));
        }
    }
}
"""


def count(tree):
    """Each counter goes behind a line that the crates had when this was written; one that is gone is told, not guessed."""
    crates = Path(tree) / "crates"

    def after(path, pattern, text):
        file = crates / path
        was = file.read_text()
        now, n = re.subn(pattern, lambda m: m[0] + text, was)
        if n != 1:
            sys.exit(f"{path}: {n} places for {pattern!r}: say where the counter goes now, in .github/x86-bench.py")
        file.write_text(now)

    (crates / "emu-x86interp/src/bench.rs").write_text(RAN)
    (crates / "emu-x86soft/src/bench.rs").write_text(MADE)
    after("emu-x86interp/src/lib.rs", r"(?m)^mod access;\n", "pub mod bench;\n")
    after("emu-x86interp/src/lib.rs", r"(?m)^pub fn step<[^{]*\{\n", "    bench::ran(insn);\n")
    after("emu-x86soft/src/lib.rs", r"(?m)^mod check;\n", "mod bench;\n")
    more = ""
    if "pub fn profile(" in (crates / "emu-x86soft/src/lib.rs").read_text():
        more = '        for line in self.profile(cpu).lines() {\n            eprintln!("bench: {cpu}| {line}");\n        }\n'
    after("emu-x86soft/src/lib.rs", r"pub fn counters\(&self, cpu: usize\) -> Counters \{\n", "        bench::print();\n" + more)
    after(
        "emu-x86soft/src/translate.rs",
        r"bus\.counters\.blocks \+= 1;\n",
        '            crate::bench::made(key.frame + from, format!("{:?}", key.mode));\n',
    )


# A symbol's group is the first whose pattern it matches.
GROUPS = [
    ("a lock that another thread has", r"lock_contended|Mutex.*::(lock|wake)"),
    ("waiting for the other vCPUs", r"Grace>::(wait|exclusive|start)|Exclusive|Waiting|Claim|Settling|spin_loop"),
    ("interrupts between vCPUs", r"Mail>|Bell>|Doorbell|Remote>|Irq>|irq::|smp::|Lapic"),
    ("evicting blocks", r"used_lines|collect|Books>::(remove|clear)|evict|retire"),
    ("translating", r"x86gen|iced|x86dec|encode_point|publish|patch|::watch|x86cache::host"),
    ("finding blocks", r"Cache>::(point|block_at|still_has|page|find|link)|next_point|Table>::find|set_page|set_jump"),
    ("a miss of the first TLB or the jump cache", r"simee_x86run_(miss|indirect)|Shortcuts"),
    ("the interpreter", r"interp|Decoded|instruction|::plain|Vector"),
    ("entering, leaving, the loop", r"Area>::|Grace>|Inside|start|Machine>::run|Vcpu>"),
    ("TLB, walks, memory", r"Bus|Tlb|walk|Memory>|Found"),
]
# How long a futex or a halt sleeps isn't here: the clock of `perf` counts a thread only while it runs.
KERNEL = [
    ("futex", r"futex|plist|wake_q"),
    ("membarrier and IPIs", r"membarrier|smp_call|ipi|flush_tlb|sync_core"),
    ("scheduling", r"sched|switch|rq_lock|try_to_wake|ttwu|enqueue|dequeue|pick_|update_curr|hrtimer"),
    ("page faults", r"fault|clear_page|alloc_page|folio|charge"),
]


def group(dso, symbol):
    if "simee-code" in dso:
        return "guest code"
    if "libc" in dso:
        return "libc"
    if "kernel" in dso:
        return next((f"the host's kernel, {name}" for name, pattern in KERNEL if re.search(pattern, symbol)), "the host's kernel, other")
    if not dso.startswith("emu") and dso not in ("timed", "counted"):
        return "other"
    return next((name for name, pattern in GROUPS if re.search(pattern, symbol)), "other")


def zygote_after_init(log, logcat):
    """Guest milliseconds from init starting the zygote service to ZygoteInit. Logcat brings that line seconds late, and more so
    from a slow CPU, so only its time stamp counts: a line in both logs says what the wall clock was at an uptime."""
    up = {name: re.search(r"\[ *([\d.]+)\] init: " + what, log) for name, what in (("init", "starting service 'zygote'"), ("both", BOTH))}
    wall = {name: re.search(r"(?m)^(\d\d-\d\d [\d:.]+) .*" + what, logcat) for name, what in (("zygote", ZYGOTE.decode()), ("both", BOTH))}
    if None in (*up.values(), *wall.values()):
        return None
    at = {name: datetime.strptime("2024-" + m[1], "%Y-%m-%d %H:%M:%S.%f") for name, m in wall.items()}
    return round(1000 * ((at["zygote"] - at["both"]).total_seconds() - float(up["init"][1]) + float(up["both"][1])))


# Where vCPUs' threads sleep. A halt is a plain FUTEX_WAIT (0) of `emu-x86run`; std's locks and condition variables wait with
# FUTEX_WAIT_BITSET (9).
WAITS = """
tracepoint:syscalls:sys_enter_futex /strncmp(comm, "vcpu", 4) == 0/ { @at[tid] = nsecs; @op[tid] = (uint64)(args->op & 127); }
tracepoint:syscalls:sys_exit_futex /@at[tid]/ {
  @ns[comm, @op[tid]] = sum(nsecs - @at[tid]); @n[comm, @op[tid]] = count(); delete(@at[tid]); delete(@op[tid]);
}
tracepoint:syscalls:sys_enter_membarrier /strncmp(comm, "vcpu", 4) == 0/ { @mb[tid] = nsecs; }
tracepoint:syscalls:sys_exit_membarrier /@mb[tid]/ {
  @ns[comm, (uint64)1000] = sum(nsecs - @mb[tid]); @n[comm, (uint64)1000] = count(); delete(@mb[tid]);
}
END { clear(@at); clear(@op); clear(@mb); }
"""
SLEEPS = {"0": "halted", "9": "slept for a lock or a condition", "1": "woke another", "1000": "membarrier"}


def pinned(cores):
    """The number of vCPUs, and the host's CPUs they may use: none for all."""
    where = cores[-1] if cores[-1] in "os" else ""
    if not where:
        return cores, ""
    threads = []
    for cpu in sorted(Path("/sys/devices/system/cpu").glob("cpu[0-9]*"), key=lambda c: int(c.name[3:])):
        text = (cpu / "topology/thread_siblings_list").read_text().strip()
        ids = []
        for part in text.split(","):
            first, _, last = part.partition("-")
            ids += range(int(first), int(last or first) + 1)
        if ids not in threads:
            threads.append(ids)
    if any(len(ids) < 2 for ids in threads) or len(threads) < 2:
        sys.exit(f"this host doesn't have two cores of two threads: {threads}")
    return cores[:-1], ",".join(map(str, threads[0] if where == "o" else [ids[0] for ids in threads]))


PAGES = Path("/sys/kernel/mm/transparent_hugepage")


def large_pages(settings):
    """Sets the host's two settings for large pages, and answers what they were."""
    was = {}
    for name, value in settings.items():
        was[name] = re.search(r"\[(\S+)\]", (PAGES / name).read_text())[1]
        subprocess.run(["sudo", "tee", str(PAGES / name)], input=value, text=True, stdout=subprocess.DEVNULL, check=True)
    return was


def mapped(pid):
    """MiB of the process in large pages, and of all it has. `VmHWM` is the most `Rss` ever was: where the two are close, `Pss` is
    the most there was, too. A page of the code cache counts twice in `Rss`, which has two mappings of it, and once in `Pss`."""
    text = subprocess.run(["sudo", "cat", f"/proc/{pid}/smaps_rollup", f"/proc/{pid}/status"], capture_output=True, text=True).stdout
    names = "Rss|Pss|Pss_Anon|Pss_File|Pss_Shmem|AnonHugePages|ShmemPmdMapped|VmHWM"
    return {k: int(n) // 1024 for k, n in re.findall(rf"^({names}):\s+(\d+) kB", text, re.M)}


# What the host's CPUs count, where the runner's machine lets it: user and kernel mode apart for the first two.
EVENTS = "cycles:u,instructions:u,cycles:k,instructions:k,L1-dcache-load-misses,L1-icache-load-misses,iTLB-load-misses,dTLB-load-misses,LLC-load-misses"


def hardware(text):
    """Of `perf stat -x,`: each event's count, and in brackets the percentage of the time it was counted for if that isn't all."""
    found = {}
    for line in text.splitlines():
        words = line.split(",")
        if len(words) > 4 and words[0].isdigit():
            part = float(words[4])
            found[words[2]] = f"{int(words[0]) / 1e9:.2f}" + (f" ({part:.0f}%)" if part < 99.5 else "")
    return found


MONITOR = Path("/tmp/bench-qemu.sock")


def with_monitor():
    """A script beside the installed QEMU that starts it with a monitor: `EMU_QEMU` for the reference. `None` before it is installed."""
    real = next((q for q in (Path(os.environ["ANDROID_HOME"]) / "simee/qemu").rglob("qemu-system-x86_64") if q.is_file()), None)
    if not real:
        return None
    script = real.with_name("bench-qemu")
    script.write_text(f'#!/bin/sh\ncase " $* " in *" -smp "*) set -- "$@" -monitor unix:{MONITOR},server,nowait;; esac\nexec {real} "$@"\n')
    script.chmod(0o755)
    return script


def jit():
    """What QEMU's monitor says about its translations and TLBs: the numbers of `info jit`."""
    said = b""
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(10)
        s.connect(str(MONITOR))
        s.sendall(b"info jit\n")
        while said.count(b"(qemu)") < 2:
            got = s.recv(65536)
            if not got:
                break
            said += got
    return dict(re.findall(r"(?m)^([A-Za-z][\w /-]*?)\s+(\d+)", said.decode(errors="replace").replace("\r", "")))


def vcpus(n):
    if n[-1] == "n":
        return f"{vcpus(n[:-1])}, -thp off"
    if n[-1] == "h":
        return f"{vcpus(n[:-1])}, large pages forced on for the host"
    if n[-1] in "os":
        return f"{vcpus(n[:-1])} on {'one core' if n[-1] == 'o' else 'a thread of each core'}"
    return "one vCPU" if n == "1" else f"{n} vCPUs"


def guest_counts(said):
    """What the guest's kernel counted since it started, of all its CPUs: proc_stat(5), and each named row of /proc/interrupts."""
    found = {}
    for line in said.splitlines():
        words = line.split()
        if len(words) > 1 and words[0] in ("ctxt", "processes", "softirq"):
            found[words[0]] = int(words[1])
        elif len(words) > 1 and words[0] in ("LOC:", "RES:", "CAL:", "TLB:"):
            found[words[0][:-1]] = sum(int(n) for n in words[1:] if n.isdigit())
    return found


def mean_waits(all_of):
    """The mean of each time and number, over repeated boots."""
    n = len(all_of)
    print(f"traced: {all_of}", flush=True)
    found = {}
    for what in dict.fromkeys(k for one, _ in all_of for k in one):
        each = [one.get(what, (0, None)) for one, _ in all_of]
        times = [t for _, t in each if t is not None]
        found[what] = (sum(s for s, _ in each) / n, round(sum(times) / n) if times else None)
    took = [t for _, t in all_of if t]
    return found, sum(took) / len(took) if took else None


def mean_profile(all_of):
    """The same of the samples: by group, by symbol, by vCPU, and the boot's time."""
    n = len(all_of)

    def mean(each):
        total = Counter()
        for one in each:
            total.update(one)
        return {k: v / n for k, v in total.items()}

    top = mean({(what, symbol): k for k, what, symbol in top} for _, top, _, _ in all_of)
    took = [t for *_, t in all_of if t]
    return (
        mean(groups for groups, *_ in all_of),
        [(k, *at) for at, k in sorted(top.items(), key=lambda i: -i[1])[:90]],
        mean(busy for _, _, busy, _ in all_of),
        sum(took) / len(took) if took else None,
    )


def threads(pid):
    """Seconds that the vCPUs' threads and the others of `emu` and its children ran, and that they waited for a host CPU."""
    found = {}
    children = Path(f"/proc/{pid}/task/{pid}/children").read_text().split()
    for process in [str(pid), *children]:
        for task in Path(f"/proc/{process}/task").iterdir():
            try:
                comm = (task / "comm").read_text().strip()
                ran, waited, _ = map(int, (task / "schedstat").read_text().split())
            except (OSError, ValueError):
                continue
            what = "vCPUs" if re.match(r"vcpu|CPU \d", comm) else "other threads"
            for how, ns in (("ran", ran), ("waited", waited)):
                found[f"{what} {how}"] = found.get(f"{what} {how}", 0) + ns / 1e9
    return {k: round(v, 2) for k, v in found.items()}


class Bench:
    def __init__(self):
        self.anrs, self.odd, self.stretched, self.spent, self.memory = {}, {}, {}, {}, {}
        self.idle, self.why, self.guest, self.hardware, self.jit, self.threads = {}, {}, {}, {}, {}, {}
        self.set = settings("\n".join(f"{k}: {v}" for k, v in json.loads(os.environ["SETTINGS"]).items()))
        cores = self.set["cores"].split()
        self.builds = json.loads(os.environ["ARMS"])
        # By name: `a`, or `a1` and `a4` when each build runs with one and with four vCPUs.
        self.arms = {b["name"] + (c if len(cores) > 1 else ""): (b, c) for b in self.builds for c in cores}
        self.avd = Path(os.environ["ANDROID_AVD_HOME"]) / "bench.avd"
        self.kept = self.avd.with_name("bench.kept")
        self.out = Path("out")
        self.out.mkdir(exist_ok=True)
        self.failed = []

    def command(self, arm, kind="timed"):
        native = {"EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64"}
        if arm not in self.arms:
            what, cores = REFERENCE.fullmatch(arm).groups()
            env, more = ({"EMU_X86_BOARD": "qemu"}, ["-accel", "off"]) if what == "qemu" else (native, [])
            if what == "qemu" and (script := with_monitor()):
                env["EMU_QEMU"] = str(script)
            return f"bins/{self.builds[0]['name']}/timed", env, ["-cores", cores or "1", *more]
        build, cores = self.arms[arm]
        env = native if self.set["cpu"] == "kvm" else {**native, "EMU_X86_CPU": "soft"}
        more = {"EMU_X86_COUNT": "1"} if kind == "counted" else {}
        return f"bins/{build['name']}/{kind}", {**env, **more}, ["-cores", cores]

    def restore(self):
        shutil.rmtree(self.avd, ignore_errors=True)
        subprocess.run(["cp", "-a", "--sparse=always", self.kept, self.avd], check=True)

    def boot(self, name, arm, until, kind="timed", profile=False, settle=None):
        """Milliseconds from the start of `emu` to zygote and to a completed boot, as the host sees them, and what `emu` said."""
        binary, env, args = self.command(arm, kind)
        log, logcat = self.out / f"{name}.log", self.out / f"{name}.logcat"
        named = args.index("-cores") + 1
        spec = args[named]
        was = large_pages({"enabled": "always", "shmem_enabled": "always"}) if spec.endswith("h") else {}
        cores, cpus = pinned(spec.rstrip("hn"))
        args = [*args[:named], cores, *args[named + 1 :], *(["-thp", "off"] if spec.endswith("n") else [])]
        cmd = ["taskset", "-c", cpus] if cpus else []
        cmd += [binary, "-avd", "bench", "-port", "5554", *args, "-no-audio", "-verbose", "-show-kernel"]
        cmd += ["-logcat-output", str(logcat)]
        if profile:
            # It starts `emu` itself: attached later, it can miss a vCPU's thread that is starting.
            data = str(self.out / f"{name}.data")
            cmd = ["perf", "record", "-q", "-F", str(HERTZ), "-e", "cpu-clock", "-o", data, "--", *cmd]
        # The whole host: `emu` starts QEMU as a process of its own, and nothing else runs here.
        counts = self.out / f"{name}.perf"
        counter = None
        if kind == "timed" and not profile:
            counter = subprocess.Popen(["sudo", "perf", "stat", "-a", "-x,", "-e", EVENTS, "-o", str(counts)], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        with log.open("wb") as to:
            began = time.monotonic()
            run = subprocess.Popen(cmd, stdout=to, stderr=to, env={**os.environ, **env})
        self.pid = run.pid
        took = {}
        while time.monotonic() - began < TIMEOUT and run.poll() is None:
            for what, file, words in (("init", log, INIT), ("zygote", logcat, ZYGOTE), ("completed", log, COMPLETED)):
                if what not in took and file.exists() and words in file.read_bytes():
                    took[what] = round((time.monotonic() - began) * 1000)
            if until in took:
                break
            time.sleep(0.05)
        if kind == "timed" and not profile and until in took:
            self.threads[name] = threads(run.pid)
            print(f"{name}: threads {self.threads[name]}", flush=True)
        if counter:
            subprocess.run(["sudo", "pkill", "-INT", "-x", "perf"], check=False)
            counter.wait(30)
            said = subprocess.run(["sudo", "cat", str(counts)], capture_output=True, text=True).stdout
            self.hardware[name] = hardware(said)
            print(f"{name}: hardware {self.hardware[name] or said[:600]}", flush=True)
        if "EMU_QEMU" in env and Path(env["EMU_QEMU"]).name == "bench-qemu" and until in took:
            try:
                self.jit[name] = jit()
            except OSError as e:
                print(f"{name}: no monitor: {e}", flush=True)
            print(f"{name}: info jit {self.jit.get(name)}", flush=True)
        if until == "completed" and until in took:
            ask = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", "emulator-5554", "shell"]
            try:
                # The guest's own count of its CPUs' time since it started, in hundredths of a second (proc_stat(5)).
                said = subprocess.run([*ask, "getprop ro.hw_timeout_multiplier; head -1 /proc/stat"], capture_output=True, text=True, timeout=30).stdout
                stretched, _, stat = said.strip().partition("cpu ")
                self.stretched[name] = stretched.strip() or "unset"
                self.idle[name] = [int(n) / 100 for n in stat.split()[:7]]
            except subprocess.TimeoutExpired:
                self.stretched[name] = "no answer"
            try:
                said = subprocess.run([*ask, "su 0 cat /proc/stat; su 0 cat /proc/interrupts"], capture_output=True, text=True, timeout=30).stdout
                self.guest[name] = guest_counts(said)
                print(f"{name}: guest {self.guest[name]}", flush=True)
            except subprocess.TimeoutExpired:
                pass
        if settle and until in took:
            settle()
        emu = run.pid
        if profile and run.poll() is None:
            emu = int(Path(f"/proc/{run.pid}/task/{run.pid}/children").read_text().split()[0])
        children = Path(f"/proc/{run.pid}/task/{run.pid}/children")
        for pid in [run.pid, *(children.read_text().split() if children.exists() else [])]:
            found = mapped(pid)
            print(f"{name}: memory of {pid} {found}", flush=True)
            total = self.memory.setdefault(name, Counter())
            total.update(found)
        large_pages(was)
        for sig in (signal.SIGINT, signal.SIGKILL):
            if run.poll() is None:
                os.kill(emu, sig)
            try:
                run.wait(60)
                break
            except subprocess.TimeoutExpired:
                print(f"{name}: emu didn't end by {sig.name}", flush=True)
        text = log.read_text(errors="replace")
        later = zygote_after_init(text, logcat.read_text(errors="replace") if logcat.exists() else "")
        if "zygote" in took:
            took["zygote"] = took["init"] + later if later is not None and "init" in took else None
        said = logcat.read_text(errors="replace") if logcat.exists() else ""
        self.anrs[name] = re.findall(r"ActivityManager: ANR in (\S+)", said)
        self.odd[name] = [line.strip()[:160] for line in text.splitlines() if re.search(r"unstable|soft lockup|rcu.*stall|Oops", line)]
        # From a branch that measures more: "why: <what>: <ms> ms, <n> times".
        self.why[name] = {what: f"{float(ms) / 1000:.2f} ({n})" for what, ms, n in re.findall(r"why: (.+): ([\d.]+) ms, (\d+) times", text)}
        # Milliseconds and times of all vCPUs.
        self.spent[name] = {}
        for ms, what, n in re.findall(r"([\d.]+) ([a-z]+) \((\d+)\)", " ".join(re.findall(r"spent: ([^}]*)", text))):
            was = self.spent[name].get(what, (0, 0))
            self.spent[name][what] = (was[0] + float(ms), was[1] + int(n))
        print(f"{name}: spent {self.spent[name]} timeouts {self.stretched.get(name)} ANRs {self.anrs[name]}", flush=True)
        print(f"{name}: {took} {' '.join(f'{k}={v}' for k, v in env.items())} {' '.join(args)}", flush=True)
        if until not in took:
            self.failed.append(name)
            print("\n".join(line[:300] for line in text.splitlines()[-30:]), flush=True)
        return took, text

    def first(self):
        """KVM makes the disk every boot starts from, so no arm has another's leftovers."""

        def settle():
            time.sleep(20)
            adb = f"{os.environ['ANDROID_HOME']}/platform-tools/adb"
            subprocess.run([adb, "-s", "emulator-5554", "shell", "sync"], timeout=60, check=True)

        self.boot("first", "kvm", "completed", settle=settle)
        if self.failed:
            sys.exit("the first boot failed")
        shutil.rmtree(self.kept, ignore_errors=True)
        self.avd.rename(self.kept)
        subprocess.run(["du", "-sh", str(self.kept)], check=True)

    def profile(self, name):
        data = self.out / f"{name}.data"
        cmd = ["perf", "report", "-i", str(data), "-F", "sample,comm,dso,sym", "-t", "~", "--stdio"]
        text = subprocess.run(cmd, capture_output=True, text=True, errors="replace").stdout
        (self.out / f"{name}.profile").write_text(text)
        data.unlink(missing_ok=True)
        groups, busy, top = {}, {}, Counter()
        for line in text.splitlines():
            parts = [p.strip() for p in line.split("~", 3)]
            if line.startswith("#") or len(parts) != 4 or not parts[0].isdigit():
                continue
            n, comm, dso, symbol = int(parts[0]), *parts[1:]
            what = group(dso, symbol) if comm.startswith("vcpu") else "other threads"
            groups[what] = groups.get(what, 0) + n
            if comm.startswith("vcpu"):
                busy[comm] = busy.get(comm, 0) + n
            # Of all vCPUs together.
            top[what, symbol] += n
        return groups, [(n, *at) for at, n in top.most_common(400)], busy

    def waits(self, arm, until):
        """Seconds and times, of all vCPUs, for each thing their threads did in the kernel or waited for; and the boot's seconds."""
        name = f"{arm}-waits"
        out, script, found = self.out / f"{name}.json", self.out / "waits.bt", {}
        script.write_text(WAITS)
        with out.open("wb") as to:
            tracer = subprocess.Popen(["sudo", "bpftrace", "-f", "json", str(script)], stdout=to, stderr=subprocess.STDOUT)
        began = time.monotonic()
        while b"attached_probes" not in out.read_bytes() and tracer.poll() is None and time.monotonic() - began < 60:
            time.sleep(0.2)

        def settle():
            for task in Path(f"/proc/{self.pid}/task").iterdir():
                if (task / "comm").read_text().startswith("vcpu"):
                    for what, ns in zip(("ran", "waited for a host CPU"), (task / "schedstat").read_text().split()):
                        seconds, _ = found.get(what, (0, None))
                        found[what] = (seconds + int(ns) / 1e9, None)
            subprocess.run(["sudo", "pkill", "-INT", "-x", "bpftrace"], check=False)
            tracer.wait(60)

        took = self.boot(name, arm, until, settle=settle)[0].get(until)
        if tracer.poll() is None:
            subprocess.run(["sudo", "pkill", "-KILL", "-x", "bpftrace"], check=False)
        maps = {}
        for line in out.read_text(errors="replace").splitlines():
            try:
                got = json.loads(line)
            except ValueError:
                print(f"{name}: bpftrace: {line[:300]}", flush=True)
                continue
            if got.get("type") in ("map", "stats"):
                maps.update(got["data"])
        for key, ns in maps.get("@ns", {}).items():
            op = key.rpartition(",")[2]
            seconds, times = found.get(SLEEPS.get(op, f"futex {op}"), (0, 0))
            found[SLEEPS.get(op, f"futex {op}")] = (seconds + ns / 1e9, times + maps.get("@n", {}).get(key, 0))
        return found, took

    def run(self):
        until, rounds = self.set["until"], int(self.set["rounds"])
        names = list(self.arms)
        order = [r for r in self.set["references"].split() if r != "none"] + names
        self.first()
        times, logs = {a: [] for a in order}, {}
        for n in range(rounds):
            for arm in order if n % 2 == 0 else reversed(order):
                self.restore()
                took, logs[arm] = self.boot(f"{arm}-{n + 1}", arm, until)
                times[arm].append(took)
        profiles, counted, waits = {}, {}, {}
        if self.set["cpu"] == "soft" and self.set["counts"] != "no":
            repeats = int(self.set["details"])
            for n in range(repeats):
                for arm in names if n % 2 == 0 else reversed(names):
                    self.restore()
                    waits.setdefault(arm, []).append(self.waits(arm, until))
                    if self.set["counts"] == "waits":
                        continue
                    self.restore()
                    took = self.boot(f"{arm}-profile", arm, until, profile=True)[0]
                    profiles.setdefault(arm, []).append((*self.profile(f"{arm}-profile"), took.get(until)))
            waits = {a: mean_waits(w) for a, w in waits.items()}
            for arm, all_of in profiles.items():
                for groups, _, busy, took in all_of:
                    print(f"{arm}: a profile {took} {busy} { {k: round(n / HERTZ, 1) for k, n in groups.items()} }", flush=True)
            profiles = {a: mean_profile(p) for a, p in profiles.items()}
            for arm in names:
                if self.set["counts"] == "yes":
                    self.restore()
                    counted[arm] = self.boot(f"{arm}-counted", arm, until, kind="counted")[1]
        self.table(order, names, times, logs, profiles, counted, waits)
        if self.failed:
            sys.exit(f"did not get to {until}: {', '.join(self.failed)}")

    def table(self, order, names, times, logs, profiles, counted, waits):
        until = self.set["until"]
        cpu = subprocess.run(["lscpu"], capture_output=True, text=True).stdout
        model = re.search(r"Model name:\s*(.*)", cpu)
        rows = [["", *order]]

        def row(title, cell, arms=order):
            rows.append([title, *(cell(a) if a in arms else "" for a in order)])

        for what in ("init", "zygote", "completed"):
            got = {a: [t[what] / 1000 for t in times[a] if t.get(what) is not None] for a in order}
            if any(got.values()):
                row(f"{NAMES[what]}, median s", lambda a, got=got: f"{statistics.median(got[a]):.1f}" if got[a] else "never")
                row(f"{NAMES[what]}, each s", lambda a, got=got: " ".join(f"{s:.1f}" for s in got[a]))
        rounds = range(1, 1 + int(self.set["rounds"]))
        row("ro.hw_timeout_multiplier in the guest", lambda a: " ".join(self.stretched.get(f"{a}-{n}", "?") for n in rounds))
        guest = lambda a: [t for n in rounds if len(t := self.idle.get(f"{a}-{n}", [])) == 7]
        row("the guest's own count at completed, s of all vCPUs: busy", lambda a: " ".join(f"{sum(t) - t[3] - t[4]:.1f}" for t in guest(a)))
        row("the guest's own count at completed, s of all vCPUs: idle", lambda a: " ".join(f"{t[3]:.1f}" for t in guest(a)))
        row("the guest's own count at completed, s of all vCPUs: idle with I/O under way", lambda a: " ".join(f"{t[4]:.1f}" for t in guest(a)))
        for key, title in (("ctxt", "context switches"), ("processes", "processes and threads made"), ("softirq", "soft interrupts"), ("LOC", "timer interrupts"), ("RES", "reschedule IPIs"), ("CAL", "function call IPIs"), ("TLB", "TLB shootdowns")):
            row(f"the guest's own count at completed: {title}", lambda a, key=key: " ".join(str(self.guest.get(f"{a}-{n}", {}).get(key, "?")) for n in rounds))
        for what in ("vCPUs ran", "vCPUs waited", "other threads ran", "other threads waited"):
            row(f"host, s: {what}, each", lambda a, what=what: " ".join(str(self.threads.get(f"{a}-{n}", {}).get(what, "-")) for n in rounds))
        for what in dict.fromkeys(k for a in order for n in rounds for k in self.hardware.get(f"{a}-{n}", {})):
            row(f"the host's CPUs, 10^9 of {what}, each", lambda a, what=what: " ".join(self.hardware.get(f"{a}-{n}", {}).get(what, "-") for n in rounds))
        for what in dict.fromkeys(k for a in order for n in rounds for k in self.jit.get(f"{a}-{n}", {})):
            row(f"QEMU's info jit: {what}, each", lambda a, what=what: " ".join(self.jit.get(f"{a}-{n}", {}).get(what, "-") for n in rounds))
        for what in dict.fromkeys(k for a in names for n in rounds for k in self.why.get(f"{a}-{n}", {})):
            row(f"all vCPUs, why: {what}, s (times), each", lambda a, what=what: " ".join(self.why.get(f"{a}-{n}", {}).get(what, "-") for n in rounds), names)
        for what in dict.fromkeys(k for a in names for n in rounds for k in self.spent.get(f"{a}-{n}", {})):
            each = lambda a, what=what: [self.spent.get(f"{a}-{n}", {}).get(what, (0, 0)) for n in rounds]
            row(f"all vCPUs: {what}, s (times), each", lambda a, each=each: " ".join(f"{ms / 1000:.2f} ({n})" for ms, n in each(a)), names)
        for what in dict.fromkeys(k for a in order for n in rounds for k in self.memory.get(f"{a}-{n}", {})):
            row(f"emu's memory at {until}, MiB: {what}, each", lambda a, what=what: " ".join(str(self.memory.get(f"{a}-{n}", {}).get(what, "-")) for n in rounds))
        row("ANRs, each", lambda a: " ".join(str(len(self.anrs.get(f"{a}-{n}", []))) for n in rounds))
        row("ANRs, whose", lambda a: " ".join(sorted({w for n in rounds for w in self.anrs.get(f"{a}-{n}", [])})) or "nobody's")
        row("unstable clock, lockups, stalls", lambda a: "; ".join(dict.fromkeys(o for n in rounds for o in self.odd.get(f"{a}-{n}", []))) or "none")
        # Of each vCPU, in their order.
        own = {a: [dict(re.findall(r"(\w+): (\d+)", c)) for c in re.findall(r"vcpu\d+ Counters \{(.*?)\}", logs[a])] for a in names}

        def counter(a, key):
            each = [int(c[key]) for c in own[a] if key in c]
            return "n/a" if not each else str(each[0]) if len(each) == 1 else f"{sum(each)} = {' + '.join(map(str, each))}"

        for key in dict.fromkeys(k for cpus in own.values() for c in cpus for k in c):
            row(f"last timed boot: {key}", lambda a, key=key: counter(a, key), names)
        if counted:
            # The vCPUs end one after another, so what a later one did comes in lines of its own. Those add up, except that a place
            # which was in the first lines too counts again.
            made = {a: [sum(map(int, n)) for n in zip(*re.findall(r"bench: made (\d+) places (\d+)", counted[a]))] for a in names}
            row("counted boot: places translated", lambda a: str(made[a][1]) if made[a] else "n/a", names)
            row("counted boot: repeats", lambda a: str(made[a][0] - made[a][1]) if made[a] else "n/a", names)
            ran = {a: Counter() for a in names}
            for a in names:
                for n, form in re.findall(r"bench: ran (\d+) (\w+)", counted[a]):
                    ran[a][form] += int(n)
            row("counted boot: interpreted", lambda a: str(sum(ran[a].values())), names)
            most = sorted({f for c in ran.values() for f in c}, key=lambda f: -max(c.get(f, 0) for c in ran.values()))
            for form in most[:30]:
                row(f"interpreted: {form}", lambda a, form=form: str(ran[a].get(form, 0)), names)
        if waits:
            row(f"traced boot: {NAMES[until]}, s", lambda a: f"{waits[a][1] / 1000:.1f}" if waits[a][1] else "never", names)

            def waited(a, what):
                seconds, times = waits[a][0].get(what, (0, None))
                return f"{seconds:.1f}" + (f" ({times} times)" if times is not None else "")

            for what in dict.fromkeys(k for found, _ in waits.values() for k in found):
                row(f"traced boot, s of all vCPUs: {what}", lambda a, what=what: waited(a, what), names)
        if profiles:
            row(f"profile: {NAMES[until]}, s", lambda a: f"{profiles[a][3] / 1000:.1f}" if profiles[a][3] else "never", names)
            row("profile: each vCPU ran, s", lambda a: " ".join(f"{n / HERTZ:.1f}" for _, n in sorted(profiles[a][2].items())), names)
        groups = {k for p in profiles.values() for k in p[0]}
        for what in sorted(groups, key=lambda k: -max(p[0].get(k, 0) for p in profiles.values())):
            row(f"profile, s of all vCPUs: {what}", lambda a, what=what: f"{profiles[a][0].get(what, 0) / HERTZ:.1f}", names)
        text = [f"## API 36 to {self.set['until']} on {model[1] if model else 'an unnamed CPU'}, {os.cpu_count()} CPUs", ""]
        for a, (build, cores) in self.arms.items():
            merged = f", with {build['merge'][:9]} merged in" if build["merge"] else ""
            text.append(f"- {a}: {build['ref']} at {build['sha'][:9]}{merged}, on {self.set['cpu']}, {vcpus(cores)}")
        for a in order[: len(order) - len(names)]:
            what, cores = REFERENCE.fullmatch(a).groups()
            of = "patched QEMU without KVM" if what == "qemu" else f"{self.builds[0]['ref']} on KVM"
            text.append(f"- {a}: {of}, {vcpus(cores or '1')}")
        text += [""]
        text += ["| " + " | ".join(r) + " |" for r in rows[:1]] + ["|---" * len(rows[0]) + "|"]
        text += ["| " + " | ".join(r) + " |" for r in rows[1:]]
        for a, (_, top, *_) in profiles.items():
            text += ["", f"Most time in {a}:", "", "```"]
            text += [f"{n / HERTZ:6.2f} s  {what:41} {symbol[:110]}" for n, what, symbol in top] + ["```"]
        for a in names:
            lines = re.findall(r"(?m)^bench: (\d+)\| (.*)", counted.get(a, ""))
            for cpu in dict.fromkeys(cpu for cpu, _ in lines):
                text += ["", f"Counts of {a}, vCPU {cpu}:", "", "```", *(line for of, line in lines if of == cpu), "```"]
        (self.out / "table.md").write_text("\n".join(text) + "\n")
        print("\n=== TABLE", *text, "=== END", sep="\n", flush=True)
        if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
            Path(summary).write_text("\n".join(text) + "\n")


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["plan"]:
            plan()
        case ["count", tree]:
            count(tree)
        case ["boot"]:
            Bench().run()
        case _:
            sys.exit(__doc__)
