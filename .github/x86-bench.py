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
import statistics
import subprocess
import sys
import time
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
    "timeouts": "10",
}
REF = re.compile(r"[A-Za-z0-9][A-Za-z0-9._/-]*")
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
    if not found["timeouts"].isdigit() or not 1 <= int(found["timeouts"]) <= 100:
        sys.exit("timeouts: 1 to 100")
    if set(found["references"].split()) - {"qemu", "qemu4", "kvm", "none"}:
        sys.exit("references: qemu, qemu4, kvm or none")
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
    after("emu-x86soft/src/lib.rs", r"pub fn counters\(&self, cpu: usize\) -> Counters \{\n", "        bench::print();\n")
    after(
        "emu-x86soft/src/translate.rs",
        r"bus\.counters\.blocks \+= 1;\n",
        '            crate::bench::made(key.frame + from, format!("{:?}", key.mode));\n',
    )


# A symbol's group is the first whose pattern it matches.
GROUPS = [
    ("evicting blocks", r"used_lines|collect|Books>::(remove|clear)|evict|retire"),
    ("translating", r"x86gen|iced|x86dec|encode_point|publish|patch|::watch|x86cache::host"),
    ("finding blocks", r"Cache>::(point|block_at|still_has|page|find|link)|next_point|Table>::find|set_page|set_jump"),
    ("the interpreter", r"interp|Decoded|instruction|::plain|Vector"),
    ("entering, leaving, the loop", r"Area>::|start|Machine>::run|Vcpu>"),
    ("TLB, walks, memory", r"Bus|Tlb|walk|Memory>|Found"),
]


def group(dso, symbol):
    if "simee-code" in dso:
        return "guest code"
    if "libc" in dso:
        return "libc"
    if "kernel" in dso:
        return "the host's kernel"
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


class Bench:
    def __init__(self):
        self.arms = json.loads(os.environ["ARMS"])
        self.set = settings("\n".join(f"{k}: {v}" for k, v in json.loads(os.environ["SETTINGS"]).items()))
        self.avd = Path(os.environ["ANDROID_AVD_HOME"]) / "bench.avd"
        self.kept = self.avd.with_name("bench.kept")
        self.out = Path("out")
        self.out.mkdir(exist_ok=True)
        self.failed = []
        self.given = {}

    def command(self, arm, kind="timed"):
        first = self.arms[0]["name"]
        native = {"EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64"}
        if arm in ("qemu", "qemu4"):
            cores = "4" if arm == "qemu4" else "1"
            return f"bins/{first}/timed", {"EMU_X86_BOARD": "qemu"}, ["-cores", cores, "-accel", "off"]
        if arm == "kvm" or self.set["cpu"] == "kvm":
            return f"bins/{first if arm == 'kvm' else arm}/timed", native, ["-cores", "1"]
        return f"bins/{arm}/{kind}", {**native, "EMU_X86_CPU": "soft"}, ["-cores", "1"]

    def restore(self):
        shutil.rmtree(self.avd, ignore_errors=True)
        subprocess.run(["cp", "-a", "--sparse=always", self.kept, self.avd], check=True)

    def boot(self, name, arm, until, kind="timed", profile=False, settle=None):
        """Milliseconds from the start of `emu` to zygote and to a completed boot, as the host sees them, and what `emu` said."""
        binary, env, args = self.command(arm, kind)
        log, logcat = self.out / f"{name}.log", self.out / f"{name}.logcat"
        cmd = [binary, "-avd", "bench", "-port", "5554", *args, "-no-audio", "-verbose", "-show-kernel"]
        cmd += ["-logcat-output", str(logcat)]
        if profile:
            # It starts `emu` itself: attached later, it can miss a vCPU's thread that is starting.
            data = str(self.out / f"{name}.data")
            cmd = ["perf", "record", "-q", "-F", str(HERTZ), "-e", "cpu-clock", "-o", data, "--", *cmd]
        with log.open("wb") as to:
            began = time.monotonic()
            run = subprocess.Popen(cmd, stdout=to, stderr=to, env={**os.environ, "EMU_TIMEOUT_MULTIPLIER": self.set["timeouts"], **env})
        took = {}
        while time.monotonic() - began < TIMEOUT and run.poll() is None:
            for what, file, words in (("init", log, INIT), ("zygote", logcat, ZYGOTE), ("completed", log, COMPLETED)):
                if what not in took and file.exists() and words in file.read_bytes():
                    took[what] = round((time.monotonic() - began) * 1000)
            if until in took:
                break
            time.sleep(0.05)
        if settle and until in took:
            settle()
        emu = run.pid
        if profile and run.poll() is None:
            emu = int(Path(f"/proc/{run.pid}/task/{run.pid}/children").read_text().split()[0])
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

    def ask(self, arm):
        """Which timeouts the guest has, after its time was taken: an older emu stretches them on QEMU alone."""
        adb = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", "emulator-5554"]
        try:
            subprocess.run([*adb, "wait-for-device"], timeout=90, check=True)
            said = subprocess.run([*adb, "shell", "getprop", "ro.hw_timeout_multiplier"], timeout=30, capture_output=True, text=True)
            self.given[arm] = said.stdout.strip() or "1"
        except (subprocess.SubprocessError, OSError):
            pass

    def profile(self, name):
        data = self.out / f"{name}.data"
        cmd = ["perf", "report", "-i", str(data), "-F", "sample,comm,dso,sym", "-t", "~", "--stdio"]
        text = subprocess.run(cmd, capture_output=True, text=True, errors="replace").stdout
        (self.out / f"{name}.profile").write_text(text)
        data.unlink(missing_ok=True)
        groups, top = {}, []
        for line in text.splitlines():
            parts = [p.strip() for p in line.split("~", 3)]
            if line.startswith("#") or len(parts) != 4 or not parts[0].isdigit():
                continue
            n, comm, dso, symbol = int(parts[0]), *parts[1:]
            what = group(dso, symbol) if comm.startswith("vcpu") else "other threads"
            groups[what] = groups.get(what, 0) + n
            top.append((n, what, dso, symbol))
        return groups, sorted(top, reverse=True)[:40]

    def run(self):
        until, rounds = self.set["until"], int(self.set["rounds"])
        names = [a["name"] for a in self.arms]
        order = [r for r in self.set["references"].split() if r != "none"] + names
        self.first()
        times, logs = {a: [] for a in order}, {}
        for n in range(rounds):
            for arm in order if n % 2 == 0 else reversed(order):
                self.restore()
                ask = None if arm in self.given else lambda arm=arm: self.ask(arm)
                took, logs[arm] = self.boot(f"{arm}-{n + 1}", arm, until, settle=ask)
                times[arm].append(took)
        profiles, counted = {}, {}
        if self.set["cpu"] == "soft" and self.set["counts"] == "yes":
            for arm in names:
                self.restore()
                self.boot(f"{arm}-profile", arm, until, profile=True)
                profiles[arm] = self.profile(f"{arm}-profile")
                self.restore()
                counted[arm] = self.boot(f"{arm}-counted", arm, until, kind="counted")[1]
        self.table(order, names, times, logs, profiles, counted)
        if self.failed:
            sys.exit(f"did not get to {until}: {', '.join(self.failed)}")

    def table(self, order, names, times, logs, profiles, counted):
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
        own = {a: dict(re.findall(r"(\w+): (\d+)", m[1])) for a in names if (m := re.search(r"Counters \{(.*?)\}", logs[a]))}
        for key in dict.fromkeys(k for c in own.values() for k in c):
            row(f"last timed boot: {key}", lambda a, key=key: own.get(a, {}).get(key, "n/a"), names)
        if counted:
            made = {a: re.search(r"bench: made (\d+) places (\d+)", counted[a]) for a in names}
            row("counted boot: places translated", lambda a: made[a][2] if made[a] else "n/a", names)
            row("counted boot: repeats", lambda a: str(int(made[a][1]) - int(made[a][2])) if made[a] else "n/a", names)
            ran = {a: {f: int(n) for n, f in re.findall(r"bench: ran (\d+) (\w+)", counted[a])} for a in names}
            row("counted boot: interpreted", lambda a: str(sum(ran[a].values())), names)
            most = sorted({f for c in ran.values() for f in c}, key=lambda f: -max(c.get(f, 0) for c in ran.values()))
            for form in most[:30]:
                row(f"interpreted: {form}", lambda a, form=form: str(ran[a].get(form, 0)), names)
        groups = {k for g, _ in profiles.values() for k in g}
        for what in sorted(groups, key=lambda k: -max(g.get(k, 0) for g, _ in profiles.values())):
            row(f"profile, s: {what}", lambda a, what=what: f"{profiles[a][0].get(what, 0) / HERTZ:.1f}", names)
        text = [f"## API 36 to {self.set['until']} on {model[1] if model else 'an unnamed CPU'}, {os.cpu_count()} CPUs", ""]
        for a in self.arms:
            merged = f", with {a['merge'][:9]} merged in" if a["merge"] else ""
            text.append(f"- {a['name']}: {a['ref']} at {a['sha'][:9]}{merged}, on {self.set['cpu']}, one vCPU")
        text += ["- qemu, qemu4: patched QEMU without KVM, one and four vCPUs"]
        text += [f"- Android's timeouts: {self.set['timeouts']} times the image's asked for in every arm. Its guest says: "
                 + ", ".join(f"{a} {self.given.get(a, 'nothing')}" for a in order), ""]
        text += ["| " + " | ".join(r) + " |" for r in rows[:1]] + ["|---" * len(rows[0]) + "|"]
        text += ["| " + " | ".join(r) + " |" for r in rows[1:]]
        for a, (_, top) in profiles.items():
            text += ["", f"Most time in {a}:", "", "```"]
            text += [f"{n / HERTZ:6.2f} s  {what:28} {symbol[:110]}" for n, what, _, symbol in top] + ["```"]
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
