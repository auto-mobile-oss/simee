#!/usr/bin/env python3
"""One x86_64 image in use for a long time on simee's own x86 board (#4841), on the CPU translator or on KVM.

  x86-soak.py --emu bin/emu --app bin/soak.apk --out out --arm soft --image 36:default --cores 1 --shard 1 --minutes 20
  x86-soak.py ... --boots 40

--minutes: rounds of system apps, rotation, the test app (scripts/ci/x86-soak-app) installed, its WebView page, sound and
camera, and files that must come back the same. The guest reboots every fifth round, and emu stops and starts once.
--boots: that many starts and stops of emu on one disk, with an app launched in each.

--pressure: rounds without rotation, sound and camera, in which apps stay open while the test app's page, ART's collector in three
processes and one that takes all memory run at once: Android ends processes for memory all the time.

--starts: one boot on which so many processes start the graphics from two threads at once, or from one, and end (the app's
Starts.java). starts.jsonl gets what each was told, and scripts/ci/x86-starts-check.py judges, by a rule that it states.

An arm is soft (the translator), interpreter, check (every block compared with the interpreter), check@3 (each block's first 3 runs),
kvm, kvm@12, which gives each vCPU's thread 12% of a CPU, or qemu, the patched one without KVM. Every arm asks for Android's timeouts stretched ten times
(EMU_TIMEOUT_MULTIPLIER): without that any slow guest misses them. run.json says what the guest got.

It notes a failure and goes on: scripts/ci/x86-soak-check.py judges. A device that doesn't answer for five minutes is looked
at, killed and booted again. Being slow is no failure: the limits grow with the arm's slowness, and what the end of the run cuts
off has no verdict (`"ok": null`), like a step that the image can't do. --out gets run.json, events.jsonl, samples.tsv, a log, logcat,
dropbox and dmesg for each start of emu, tombstones/ and anr/. After each crash it also gets crash-<n>.*, exits/ and, three times at
most, a bugreport: an image without root shows a whole tombstone, with the memory map, nowhere else.

Linux on x86-64 only. It makes an AVD of its own in $ANDROID_AVD_HOME and deletes that one; the image stays.
"""

import argparse
import hashlib
import json
import os
import platform
import re
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
from pathlib import Path

# A path that can't run: the native board must not look for QEMU.
# The renderer says at this level which submission failed, and with what.
STRETCHED = {"EMU_TIMEOUT_MULTIPLIER": "10", "GFXSTREAM_LOG_LEVEL": "verbose"}
NATIVE = STRETCHED | {"EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64"}
# A first boot of API 36 takes 125 s on the translator, and took 2,900 s with the first 20 runs of each block compared.
CHECKED = {"EMU_TIMEOUT_MULTIPLIER": "100"}
ARMS = {
    "soft": NATIVE | {"EMU_X86_CPU": "soft"},
    "interpreter": NATIVE | {"EMU_X86_CPU": "interpreter"},
    "check": NATIVE | {"EMU_X86_CPU": "soft", "EMU_X86_CHECK": "1"} | CHECKED,
    "kvm": NATIVE | {"EMU_X86_CPU": "kvm"},
    "qemu": STRETCHED | {"EMU_X86_BOARD": "qemu"},
}
SLOWER = {"soft": 6, "qemu": 6, "interpreter": 60, "check": 60}
COMPLETED = b"emu: boot completed in"
PORT = 5554
APP = "dev.simee.soak"
KEPT = "/data/local/tmp/soak.kept"
STORE = "com.android.vending"
# The images that come with Google's store, which replaces itself and Play services when it likes. Others have a stub by its name.
HAS_STORE = re.compile(r"playstore|google-tv|signed")
SLEEPERS = "/data/local/tmp/sleepers"
# Screens that don't turn: a television, a car, a watch, a headset, a desktop.
FIXED = re.compile(r"tv|automotive|wear|xr|desktop")
# What a renderer with the fix for that deadlock says, once a process: work/seqno-wait-cycle of auto-mobile-oss/gfxstream.
EARLY = re.compile(r"Process=(.*?) sent seqno=\d+ while an earlier command is held")
SILENT = 300  # Seconds without an answer that make a device hung.
MIB = 1 << 20
RAM_KIB = 512 << 10
# The numbers of the starts that go wrong on purpose, which count for nothing else.
PLANTED = 900_001


class Late(Exception):
    """A command of a step didn't end in the step's time."""


class Gone(Exception):
    """This device is lost: emu exited, or Android doesn't answer. The next step needs a new boot."""


class Wrong(Exception):
    """This arm isn't the arm it was asked to be: nothing that it does counts."""


def on_kvm(pid, proc=Path("/proc")):
    """Whether this process or one that it started has KVM open: `/dev/kvm`, or a VM or vCPU made with it."""
    kinds = ("/dev/kvm", "anon_inode:kvm-vm", "anon_inode:kvm-vcpu")
    look, seen = [str(pid)], set()
    while look:
        one = look.pop()
        if one in seen:
            continue
        seen.add(one)
        for fd in (proc / one / "fd").glob("*"):
            try:
                if os.readlink(fd).startswith(kinds):
                    return True
            except OSError:
                pass  # Closed since.
        for children in (proc / one / "task").glob("*/children"):
            try:
                look += children.read_text().split()
            except OSError:
                pass
    return False


def parts(arm):
    """`kvm@10all+1cpu+ref2` is (kvm, 10, True): what follows a plus, the planner has seen to."""
    kind, _, percent = arm.partition("+")[0].partition("@")
    if kind == "check":
        return kind, 0, False
    return kind, int(percent.removesuffix("all") or 0), percent.endswith("all")


def settings(arm):
    """What emu's environment has on this arm."""
    ours = dict(ARMS[parts(arm)[0]])
    if m := re.match(r"check@(\d+)", arm):
        ours["EMU_X86_CHECK"] = m[1]
    return ours


# What Android logs of a native crash: its dump's line, or the signal alone.
CRASHED = re.compile(rb"F DEBUG   : pid: (\d+), tid: \d+, name: .*? >>> (.*?) <<<")


def slowness(arm):
    kind, percent, _ = parts(arm)
    return 100 / percent if percent else SLOWER.get(kind, 1)


def quota(percent):
    """`cpu.max` for a share of a CPU: periods as short as the kernel allows, which takes no quota under 1 ms."""
    period = max(10_000, -(-100_000 // percent))
    return f"{-(-period * percent // 100)} {period}"


def held(smaps):
    """MiB of the guest's RAM, of the translator's code and of everything else in emu, from /proc/<pid>/smaps.

    The guest's RAM is the mappings of 512 MiB and more, as in x86-native-soak.sh. The translator names its own (`simee-code`,
    `simee-vcpu`), so their size never makes them RAM. Its code fills a cache of a fixed size, which isn't a leak, so it is
    counted apart. Pss, not Rss: the translator maps the same pages several times.
    """
    ram = code = other = size = 0
    name = ""
    for line in smaps.splitlines():
        key, _, value = line.partition(":")
        if key == "Size":
            size = int(value.split()[0])
        elif key == "Pss":
            pss = int(value.split()[0])
            if "simee-code" in name:
                code += pss
            elif size >= RAM_KIB and "simee-" not in name:
                ram += pss
            else:
                other += pss
        elif re.match(r"[0-9a-f]+-[0-9a-f]+ ", line):
            name = " ".join(line.split()[5:])
    return ram // 1024, other // 1024, code // 1024


def components(text):
    """The activities that `cmd package query-activities --brief` lists, without the test app."""
    found = re.findall(r"(?m)^\s*([\w.]+/[\w.$]+)\s*$", text)
    return [c for c in dict.fromkeys(found) if not c.startswith(APP)]


def started(text):
    """Whether `am start -W` started it. Its own time limit isn't ours: that is slow, not wrong."""
    if m := re.search(r"(?m)^(Error.*|.*Exception.*)$", text):
        return False, m[1][:200]
    status = re.search(r"Status: (\w+)", text)
    total = re.search(r"TotalTime: (\d+)", text)
    if status and status[1] in ("ok", "timeout"):
        return True, f"{total[1]} ms" if total else status[1]
    return False, " ".join(text.split())[:200] or "am start said nothing"


# A page whose script answers and whose frames stop: `webview` passed, `frames` didn't.
STALLED = "stalled"


def answer(text, number):
    """What the test app said to the request `number`: (True, False or None, its detail), or None if nothing yet."""
    m = re.search(rf"simee-soak\s*: \w+ (ok|fail|none|stalled) #{number} (.*)", text)
    if not m:
        return None
    note = m[2].strip()[:300]
    return {"ok": True, "stalled": True, "fail": False, "none": None}[m[1]], f"{STALLED} {note}" if m[1] == "stalled" else note


def shape(text):
    m = re.search(r"\bcur=(\d+)x(\d+)", text)
    return (int(m[1]), int(m[2])) if m else None


def last_line(text):
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    own = [line for line in lines[-200:] if re.search(r"emu: |panicked|Segmentation|abort", line)]
    return (own or lines or ["no output"])[-1][:300]


class Follow:
    """What is added to a file: how often a word was, and the text since the last look."""

    def __init__(self, path):
        self.path, self.at = Path(path), 0

    def more(self):
        if not self.path.exists():
            return b""
        with self.path.open("rb") as f:
            # emu rolled it over and began a new one.
            if os.fstat(f.fileno()).st_size < self.at:
                self.at = 0
            f.seek(self.at)
            data = f.read()
        # Whole lines only: the rest of one comes with the next look.
        data = data[: data.rfind(b"\n") + 1]
        self.at += len(data)
        return data


def root(path, text):
    subprocess.run(["sudo", "tee", str(path)], input=str(text), text=True, stdout=subprocess.DEVNULL, check=True)


class Soak:
    def __init__(self, args):
        self.args = args
        self.emu_bin = str(Path(args.emu).resolve())
        self.adb_bin = f"{os.environ['ANDROID_HOME']}/platform-tools/adb"
        self.out = Path(args.out)
        self.avd = f"x86-soak-{os.getpid()}"
        self.slow = slowness(args.arm)
        self.kind, self.percent, self.whole = parts(args.arm)
        # With `--tries`, the boot isn't what is asked about: the brake comes after it.
        self.braking = not args.tries
        self.fixed = bool(FIXED.search(args.image.partition(":")[2]))
        # A hosted runner's job ends after 355 minutes, whatever is asked.
        self.total = min(args.minutes or args.most, 330) * 60
        self.start_clock()
        self.emu = None
        self.boot = self.rounds = self.booted = 0
        self.round = None
        self.boot_took = 0
        self.rebooted = self.restarted = False
        self.is_root = False
        self.timeouts = None
        self.store = None
        self.installed = False
        self.kept = None
        self.apps = []
        self.settings = None
        self.asked = 0
        self.seen = {}
        self.planted, self.logcat_by = False, None
        self.hangs = 0
        self.crashes, self.crashed, self.reports, self.known = None, 0, 0, set()
        self.started, self.sums = 0, {"vulkan": 0, "egl": 0}
        self.lock = threading.Lock()
        self.over = threading.Event()

    def start_clock(self):
        """Called again once the image is there: its download isn't use."""
        self.began, self.zero = time.time(), time.monotonic()
        self.end = self.zero + self.total
        # The last of it is for what Android has to say about its crashes, and for a clean stop.
        self.work_end = self.end - min(150 if self.slow > 1 else 75, self.total * 0.3)
        self.until = self.work_end

    # What is written down.

    def now(self):
        return time.monotonic() - self.zero

    def note(self, what, ok, took=0.0, note="", **more):
        event = {"t": round(self.now(), 1), "boot": self.boot, "round": self.round, "what": what, "ok": ok, "asked": self.asked}
        event |= {"took": round(took, 1), "note": " ".join(str(note).split())[:400], **more}
        with self.lock, (self.out / "events.jsonl").open("a") as f:
            f.write(json.dumps(event) + "\n")
        verdict = {True: "ok", False: "FAILED", None: "none"}[ok]
        print(f"{event['t']:7.0f} s  boot {self.boot} round {self.round}  {what}: {verdict}, {event['took']} s  {event['note']}", flush=True)

    def write_run(self, ended=None):
        cpu = re.search(r"model name\s*: (.*)", Path("/proc/cpuinfo").read_text())
        commit = Path(self.emu_bin + ".commit")
        a = self.args
        run = {
            "kind": "starts" if a.starts else "soak",
            "arm": a.arm,
            "image": a.image,
            "cores": a.cores,
            "memory": a.memory,
            "shard": a.shard,
            "pressure": a.pressure,
            "asked": next({unit: n} for unit in ("boots", "tries", "starts", "minutes") if (n := getattr(a, unit))),
            "host_cpu": cpu[1] if cpu else "unknown",
            "emu": commit.read_text().strip() if commit.exists() else "",
            "timeouts": self.timeouts,
            "store": self.store,
            "planted": self.planted,
            "began": round(self.began),
            "ended": ended,
            "rounds": self.rounds,
            "boots": self.boot,
        }
        (self.out / "run.json").write_text(json.dumps(run, indent=1) + "\n")

    def path(self, what):
        return self.out / f"boot-{self.boot}.{what}"

    # adb, always within the step's time.

    def adb(self, *args, seconds=None, to=None):
        """The exit code and what it said. `Late` if it takes longer than the step or `seconds` allow."""
        left = max(self.until - time.monotonic(), 0.1)
        limit = min(left, seconds) if seconds else left
        cmd = [self.adb_bin, "-s", f"emulator-{PORT}", *args]
        try:
            got = subprocess.run(cmd, timeout=limit, stdin=subprocess.DEVNULL, stdout=to or subprocess.PIPE, stderr=subprocess.STDOUT)
        except subprocess.TimeoutExpired:
            raise Late(f"`adb {' '.join(args)[:120]}` didn't end in {limit:.0f} s") from None
        return got.returncode, (got.stdout or b"").decode(errors="replace").replace("\r", "")

    def shell(self, command, seconds=None):
        return self.adb("shell", command, seconds=seconds)[1]

    def answers(self, limit):
        """Seconds until a shell in the guest answered, or None."""
        began = time.monotonic()
        before, self.until = self.until, min(began + limit, self.end)
        try:
            while time.monotonic() < self.until and self.emu.poll() is None:
                try:
                    if self.shell("echo up", seconds=30).split()[-1:] == ["up"]:
                        return time.monotonic() - began
                except Late:
                    pass
                time.sleep(1)
            return None
        finally:
            self.until = before

    # Steps.

    def step(self, what, limit, do):
        """Runs `do`, which returns (ok, note), in at most `limit` seconds of KVM's time, and notes what came of it."""
        began = time.monotonic()
        self.until = min(began + limit * self.slow, self.work_end)
        if began >= self.work_end:
            return None
        try:
            ok, note = do()
        except Late as e:
            ok, note = False, str(e)
        except (OSError, ValueError, LookupError) as e:
            ok, note = False, f"this script: {type(e).__name__}: {e}"
        if ok is False and time.monotonic() >= self.work_end - 1:
            ok, note = None, f"cut off by the end of the run: {note}"
        self.still_runs(what)
        self.note(what, ok, time.monotonic() - began, note)
        if ok is False:
            self.check_answers()
        self.keep_crash(what)
        return ok

    def keep_crash(self, what):
        """After a native crash: everything that Android has on it, before it is overwritten or cut."""
        # Logcat's stream begins with what it had said already when adb comes back.
        found = {(int(m[1]), m[2].decode()) for m in CRASHED.finditer(self.crashes.more())} - self.known
        if not found:
            return
        self.known |= found
        self.crashed += 1
        if self.args.starts and self.crashed > 12:
            # A crash that comes by the dozen is known by then, and Android's own copies of the last ones are taken at the end.
            return
        n, before, self.until = self.crashed, self.until, min(time.monotonic() + 120 * min(self.slow, 6), self.end - 20)
        who = ", ".join(f"{name} ({pid})" for pid, name in sorted(found))
        print(f"crash {n}, during {what}: {who}", flush=True)
        try:
            (self.out / f"crash-{n}.emu.log").write_text(self.tail(1 << 20))
            # Its dump may still be on its way into the dropbox.
            time.sleep(min(2 * self.slow, 15))
            for tag in ("SYSTEM_TOMBSTONE", "native_crash"):
                with (self.out / f"crash-{n}.{tag}").open("wb") as to:
                    self.adb("shell", f"dumpsys dropbox --print {tag} | tail -c 2000000", to=to)
            with (self.out / f"crash-{n}.txt").open("wb") as to:
                to.write(f"boot {self.boot}, round {self.round}, {self.now():.0f} s, during {what}: {who}\n".encode())
                to.flush()
                self.adb("shell", "date; cat /proc/meminfo; ps -A -o PID,PPID,USER,RSS,NAME; dumpsys activity exit-info | head -c 500000", to=to)
            there = "/data/local/tmp/exits"
            packages = "$(dumpsys activity exit-info | sed -n 's/^ *package: *//p' | sort -u)"
            run = f"CLASSPATH=/data/local/tmp/soak.apk app_process / dev.simee.soak.Exits {there} {packages}"
            self.adb("push", str(Path(self.args.app).resolve()), "/data/local/tmp/soak.apk")
            for _ in range(4):
                # Android knows of an exit some seconds after the crash.
                said = self.shell(run)
                if any(f"-{pid}.tombstone.pb: " in said for pid, _ in found):
                    break
                time.sleep(5)
            print(said.strip(), flush=True)
            self.adb("pull", there, str(self.out))
            if what == "plant":
                # A whole tombstone of the crash on purpose, or none of a real one would come either.
                whole = [f for pid, _ in found for f in (self.out / "exits").glob(f"*-{pid}.tombstone.pb") if f.stat().st_size > 65536]
                self.note("kept", bool(whole), 0, f"the tombstone of the crash on purpose: {', '.join(f'{f.stat().st_size} bytes' for f in whole) or 'not whole, or not there'}")
        except Late as e:
            print(f"crash {n}: {e}", flush=True)
            if what == "plant":
                self.note("kept", False, 0, f"the crash on purpose: {e}")
        # The planted ones are known: one report of an arm that saw another.
        ours = not self.args.pressure and all(name == APP for _, name in found) and what == "plant" and not self.args.crash
        if not ours and self.reports < 3 and not self.is_root and self.work_end - time.monotonic() > 300:
            self.reports += what != "plant"
            limit = min(900, self.work_end - time.monotonic())
            self.until = time.monotonic() + limit
            try:
                said = self.adb("bugreport", str((self.out / f"crash-{n}.bugreport.zip").resolve()))[1]
                print(f"crash {n}: {last_line(said)}", flush=True)
            except Late as e:
                print(f"crash {n}: {e}", flush=True)
        self.until = before

    def still_runs(self, what):
        if self.emu.poll() is not None:
            self.note("emu", False, 0, f"exit {self.emu.returncode} during {what}: {last_line(self.tail())}")
            raise Gone("emu exited")

    def check_answers(self):
        took = self.answers(SILENT)
        self.still_runs("a wait for adb")
        if took is None and time.monotonic() < self.work_end:
            self.note("shell", False, SILENT, f"no answer from adb in {SILENT} s")
            raise Gone("no answer")
        if took is not None and took > 30:
            self.note("shell", True, took, "it answered late")

    def tail(self, size=65536):
        path = self.path("log")
        if not path.exists():
            return ""
        with path.open("rb") as f:
            f.seek(max(path.stat().st_size - size, 0))
            return f.read().decode(errors="replace")

    # Boots.

    def provision(self):
        a = self.args
        api, _, tag = a.image.partition(":")
        said = ""
        for channel in ("stable", "stable", "canary"):
            cmd = [self.emu_bin, "-provision", api, "-tag", tag, "-abi", "x86_64", "-channel", channel, "-create-avd", self.avd]
            # Where KVM is usable emu fetches QEMU only for who says that the guest won't run on it.
            cmd += ["-no-golden", "-cores", str(a.cores), "-memory", str(a.memory)] + (["-accel", "off"] if self.kind == "qemu" else [])
            # On a host without KVM, this has it fetch no QEMU for an arm that never runs one.
            env = {**os.environ, **({} if self.kind == "qemu" else settings(a.arm))}
            got = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=1200, env=env)
            said = got.stdout.decode(errors="replace")
            (self.out / "provision.log").write_text(said)
            if got.returncode == 0 and (self.kind != "qemu" or re.search(r"^(have|installed) QEMU ", said, re.M)):
                return True
            time.sleep(5)
        self.note("boot", False, 0, f"provision: {last_line(said) if got.returncode else 'no QEMU was installed'}")
        return False

    def wait_completed(self, limit):
        """Whether the guest completed one more boot. The first is counted from the start of emu's log."""
        end = min(time.monotonic() + limit, self.work_end)
        while time.monotonic() < end:
            if self.log.more().count(COMPLETED):
                return True
            if self.emu.poll() is not None:
                return self.log.more().count(COMPLETED) > 0
            time.sleep(0.2)
        return False

    def boot_limit(self):
        return 150 * self.slow

    def start(self):
        """Starts emu and waits for `sys.boot_completed`."""
        self.boot += 1
        a = self.args
        self.log, self.logcat = Follow(self.path("log")), Follow(self.path("logcat"))
        self.crashes = Follow(self.path("logcat"))
        self.known = set()
        cmd = [self.emu_bin, "-avd", self.avd, "-port", str(PORT), "-cores", str(a.cores), "-no-audio", "-verbose", "-show-kernel"]
        cmd += ["-logcat-output", str(self.path("logcat"))] + (["-accel", "off"] if self.kind == "qemu" else [])
        ours = settings(a.arm)
        if fork := re.search(r"\+(fork\d)", a.arm):
            ours["SIMEE_RENDERER"] = str(Path("bin", fork[1], "lib64").resolve())
            # emu takes a renderer named this way for a stranger's, and would draw with SwiftShader.
            cmd += ["-gpu", "lavapipe"]
        env = {**os.environ, **ours}
        print(*(f"{k}={v}" for k, v in ours.items()), *cmd, flush=True)
        began = time.monotonic()
        with self.path("log").open("wb") as to:
            self.emu = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=to, stderr=to, env=env)
        ok = self.wait_completed(self.boot_limit())
        took = time.monotonic() - began
        self.still_runs("a boot")
        if not ok:
            # A boot that the end cut off says nothing, unless none ever completed.
            cut = time.monotonic() >= self.work_end and self.booted > 0
            self.note("boot", None if cut else False, took, f"{'cut off by the end' if cut else 'not completed'} after {took:.0f} s")
            raise Gone("no boot")
        held, wanted = on_kvm(self.emu.pid), self.kind == "kvm"
        self.note("cpu", held == wanted, 0, f"emu {'has' if held else 'has not'} opened KVM, on the arm {a.arm}")
        if held != wanted:
            raise Wrong(f"the arm {a.arm} {'runs' if held else 'does not run'} on KVM")
        # A build of the renderer that emu passed over would be compared with itself.
        if "SIMEE_RENDERER" in ours:
            log = self.path("log").read_text(errors="replace")
            for sign, what in ((ours["SIMEE_RENDERER"], "renderer"), ("using Lavapipe ICD", "Vulkan driver")):
                if sign not in log:
                    self.note("cpu", False, 0, f"emu didn't take the {what} of the arm {a.arm}")
                    raise Wrong(f"the arm {a.arm} runs with another {what}")
        self.booted += 1
        self.boot_took = took
        self.note("boot", True, took)
        self.settle()

    def settle(self):
        """Root where the image gives it, a screen that stays on, and no dialog over what comes next; the logs still have every crash."""
        self.until = self.work_end
        if self.answers(SILENT) is None:
            self.still_runs("the first minutes")
            self.note("shell", False, SILENT, "the boot completed, but adb doesn't answer")
            raise Gone("no answer")
        try:
            self.adb("root", seconds=30 * self.slow)
            time.sleep(2)
            self.answers(60 * self.slow)
            self.is_root = self.shell("id -u", seconds=30 * self.slow).strip() == "0"
            got = self.shell("getprop ro.hw_timeout_multiplier", seconds=30 * self.slow).strip()
            self.timeouts = int(got) if got.isdigit() else 1
            print(f"Android's timeouts are stretched {self.timeouts} times", flush=True)
            self.write_run()
            wanted = settings(self.args.arm)["EMU_TIMEOUT_MULTIPLIER"]
            if str(self.timeouts) != wanted:
                # Arms with other timeouts can't be compared, and a slow one would have ANRs for hours.
                self.note("stretch", False, 0, f"Android's timeouts are stretched {self.timeouts} times, not {wanted}")
                raise Wrong("Android's timeouts aren't as asked for")
            self.follow_logcat()
            self.shell(
                "settings put global stay_on_while_plugged_in 7; settings put global hide_error_dialogs 1;"
                " settings put system accelerometer_rotation 0; settings put system user_rotation 0;"
                " input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard",
                seconds=60 * self.slow,
            )
        except Late as e:
            self.note("shell", None, 0, f"setting up: {e}")
        self.store_off()
        # What starts with Android is still starting.
        time.sleep(min(10 * self.slow, 60, max(self.work_end - time.monotonic(), 0)))

    def store_off(self):
        """With `--store off`, Google's store stays off on the images that have it: Android keeps that over a boot, which is looked at after each."""
        if not HAS_STORE.search(self.args.image):
            return
        if self.args.store != "off":
            self.store = "on"
            return
        self.until = min(time.monotonic() + 120 * self.slow, self.end)

        def is_off():
            return f"package:{STORE}" in self.shell(f"pm list packages -d {STORE}", seconds=30 * self.slow).split()

        try:
            stayed = is_off()
            if self.store is not None and not stayed:
                self.store = "came back on"
                self.note("store", None, 0, "it was on again after a boot")
            for _ in range(3):
                if stayed or is_off():
                    break
                said = self.shell(f"pm disable-user --user 0 {STORE}", seconds=60 * self.slow)
            else:
                stayed = is_off()
                if not stayed:
                    self.note("store", False, 0, f"it can't be turned off: {last_line(said)}")
                    raise Wrong("Google's store is on")
        except Late as e:
            self.note("store", False, 0, f"whether it is off isn't known: {e}")
            raise Wrong("Google's store may be on") from e
        self.store = self.store or "off"
        self.until = self.work_end
        self.write_run()

    def follow_logcat(self):
        """A build that isn't debuggable doesn't let init run logcat for emu's file (Play, TV and Wear images); adb's shell may."""
        path = self.path("logcat")
        if self.logcat_by is None and path.exists() and path.stat().st_size:
            return
        if self.logcat_by is None or self.logcat_by.poll() is not None:
            with path.open("ab") as to:
                cmd = [self.adb_bin, "-s", f"emulator-{PORT}", "logcat", "-v", "threadtime"]
                self.logcat_by = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=to, stderr=subprocess.DEVNULL)

    def plant(self):
        """The app crashes on purpose, once in each way: x86-soak-check.py has to find both, or these logs show no crash at all."""

        def do():
            self.shell(f"am start -S -W -n {APP}/.Main --es do egl")
            for what in ("throw", "signal"):
                self.shell(f"am start -S -W -n {APP}/.Main --es do {what}")
                # Its dump has to end before the next start kills what is left of it.
                while self.shell(f"pidof {APP}").strip():
                    if time.monotonic() > self.until:
                        return False, f"the app still runs after its `{what}`"
                    time.sleep(1)
                # Android starts the activity again that was in front, and it would crash again.
                self.shell(f"am force-stop {APP}")
            self.planted = True
            self.write_run()
            if self.args.crash:
                self.shell(f"am start -S -W -n {APP}/.Main --es do signal")
                time.sleep(10)
            return True, "a crash of each kind, on purpose"

        self.step("plant", 60, do)

    def reboot(self):
        self.rebooted = True
        self.log.more()

        def do():
            began = time.monotonic()
            try:
                self.adb("reboot", seconds=60)
            except Late:
                pass  # The connection can die with the guest before adb hears that.
            if self.wait_completed(self.until - began):
                self.boot_took = time.monotonic() - began
                return True, "adb reboot"
            return False, f"not completed after {time.monotonic() - began:.0f} s"

        ok = self.step("reboot", self.boot_limit() / self.slow, do)
        if ok is False:
            raise Gone("no reboot")
        if ok:
            self.settle()

    def stop(self):
        """SIGINT, as anyone stops emu, and SIGKILL if it doesn't end by that."""
        if self.emu is None:
            return
        began = time.monotonic()
        limit = max(min(60 if self.slow == 1 else 120, self.end - began), 20)
        if self.emu.poll() is None:
            self.emu.send_signal(signal.SIGINT)
            try:
                # -2 and 130: ended by SIGINT, by the signal itself or as a shell would say it.
                code = self.emu.wait(limit)
                self.note("stop", code in (0, -signal.SIGINT, 130), time.monotonic() - began, f"exit {code}")
            except subprocess.TimeoutExpired:
                self.threads("stop")
                self.note("stop", False, limit, f"still running {limit:.0f} s after SIGINT")
        self.kill()

    def kill(self):
        if self.emu is not None:
            if self.emu.poll() is None:
                self.emu.kill()
            self.emu.wait()
            if self.kind == "qemu":
                # Its QEMU ends after it, and holds the disks until then.
                time.sleep(5)
        if self.logcat_by is not None:
            self.logcat_by.kill()
            self.logcat_by.wait()
            self.logcat_by = None
        self.emu = None
        self.installed = False

    def threads(self, why):
        """Where emu's own threads are: a hang can be the host's side."""
        lines = [f"== emu's threads ({why})"]
        for task in sorted(Path(f"/proc/{self.emu.pid}/task").glob("*")):
            try:
                fields = (task / "stat").read_text().rsplit(")", 1)[1].split()
                lines.append(f"{task.name} {(task / 'comm').read_text().strip()} {fields[0]} utime {fields[11]} stime {fields[12]}")
            except OSError:
                pass
        with self.path("stuck.txt").open("a") as f:
            f.write("\n".join(lines) + "\n")

    def lost(self, why):
        """Looks at a device that doesn't answer or emu that is gone, takes what there is, and ends it."""
        if self.emu.poll() is None:
            self.threads(why)
            self.until = self.end
            for command in ("getprop", "ps -A", "dmesg | tail -300"):
                try:
                    text = self.shell(command, seconds=30)
                except Late as e:
                    text = str(e)
                with self.path("stuck.txt").open("a") as f:
                    f.write(f"== {command}\n{text}\n")
            if self.answers(5) is not None:
                self.collect()
        self.kill()

    # What a round does.

    def launch(self, component, stays=False):
        package = component.partition("/")[0]

        def do():
            ok, note = started(self.shell(f"am start {'' if stays else '-S'} -W -n '{component}'"))
            if ok:
                width, height = shape(self.shell("dumpsys window displays")) or (540, 960)
                x, low, high = width // 2, height * 3 // 4, height // 4
                self.shell(f"for i in 1 2; do input swipe {x} {low} {x} {high} 150; input swipe {x} {high} {x} {low} 150; done")
                if component == self.settings:
                    ok, note = self.drawn(note)
            elif "Error type 3" in note and component in self.apps and component not in self.listed():
                # Live TV on Google TV turns its own entry off once it ran.
                self.apps.remove(component)
                ok, note = None, "it is no longer among the image's apps"
            if not stays:
                self.shell(f"input keyevent KEYCODE_HOME; am force-stop {package}")
            return ok, f"{component}: {note}"

        return self.step("launch", 60, do)

    def drawn(self, note):
        """Whether a screenshot shows more than one color. An image whose display has no picture for screencap says nothing."""
        shot = self.out / "screen.png"
        checker = Path(__file__).with_name("png-drawn.py")
        for _ in range(4):
            with shot.open("wb") as to:
                self.adb("exec-out", "screencap -p 2>/dev/null", to=to)
            if shot.stat().st_size == 0:
                return True, f"{note}, no screenshot"
            if subprocess.run([sys.executable, "-I", str(checker), str(shot), "1000"], stdout=subprocess.DEVNULL).returncode == 0:
                shot.unlink()
                return True, note
            time.sleep(self.slow)
        shot.rename(self.path(f"blank-{self.round}.png"))
        return False, "the screen has one color"

    def listed(self):
        """The apps that the image shows, a phone's and a television's."""
        query = "cmd package query-activities --brief -a android.intent.action.MAIN -c android.intent.category."
        return components("\n".join(self.shell(query + c) for c in ("LAUNCHER", "LEANBACK_LAUNCHER")))

    def find_apps(self):
        """Settings is there on every image, and its lists scroll; a television's has a name of its own."""
        self.until = min(time.monotonic() + 60 * self.slow, self.work_end)
        try:
            if self.settings is None:
                usual = "com.android.settings/.Settings"
                has = components(self.shell("cmd package resolve-activity --brief -a android.settings.SETTINGS"))
                self.settings = usual if not has or has[0].startswith("com.android.settings/") else has[0]
            self.apps = self.listed()
        except Late:
            pass
        self.apps = [a for a in self.apps if a.partition("/")[0] != (self.settings or "").partition("/")[0]]

    def install(self):
        def do():
            _, said = self.adb("install", "-r", "-g", str(Path(self.args.app).resolve()))
            self.installed = "Success" in said
            return self.installed, "" if self.installed else last_line(said)

        return self.step("install", 90, do)

    def uninstall(self):
        def do():
            _, said = self.adb("uninstall", APP)
            left = self.shell(f"pm path {APP}").strip()
            self.installed = False
            return "Success" in said and not left, left or last_line(said)

        return self.step("uninstall", 60, do)

    def ask(self, what, limit):
        """Starts the test app's `what` in a new process and waits for the line it logs."""
        self.asked += 1
        number = self.asked
        self.logcat.more()
        start = f"am start -S -W -n {APP}/.Main --es do {what} --ei id {number} --ei limit {int(limit * self.slow * 0.7)}"
        if what == "press":
            start += f" --ei last {int(20 * min(self.slow, 6))}"
        ok, note = started(self.shell(start))
        if not ok:
            return ok, note
        looked, missing = time.monotonic(), 0
        while time.monotonic() < self.until:
            if got := answer(self.logcat.more().decode(errors="replace"), number):
                return got
            time.sleep(0.5)
            if time.monotonic() - looked > 5 * min(self.slow, 6):
                # Logcat's own stream can be late or gone; and an app that crashed never answers.
                if got := answer(self.shell("logcat -d -s simee-soak"), number):
                    return got
                missing = 0 if self.shell(f"pidof {APP}").strip() else missing + 1
                if missing == 2:
                    if ended := re.findall(rf"(?m)^.*(?:lowmemorykiller: Kill|ActivityManager: Killing).*{re.escape(APP)}[' /].*$", self.shell("logcat -d -t 3000")):
                        return None, f"Android ended the app: {ended[-1][-200:]}"
                    return False, "the app's process is gone, and it never answered"
                looked = time.monotonic()
        raise Late(f"no answer in {limit * self.slow:.0f} s")

    def app(self, what, limit):
        if not self.installed:
            self.note(what, None, 0, "the app isn't installed")
            return None
        kept = []
        said = Follow(self.path("log"))
        said.more()

        def do():
            came = self.ask(what, limit)
            kept.append(came)
            return came

        ok = self.step(what, limit, do)
        if what in ("webview", "press") and ok is not None:
            note = kept[0][1] if kept else ""
            shot = self.shot() if self.args.tries and ok and not note.startswith(STALLED) else None
            # Whom the renderer helped out of the deadlock while this page was drawn.
            early = EARLY.findall(said.more().decode(errors="replace"))
            self.note("frames" if ok else "page", None if not ok else not note.startswith(STALLED), 0, note, early=early, shot=shot)
            if not ok or note.startswith(STALLED):
                self.stuck()
        return ok

    def shot(self):
        """A picture of the page after its last frame: the same for every page, with a status bar that stands still."""
        time.sleep(min(self.slow, 3))
        to = self.path(f"page-{self.asked}.png")
        self.until = min(time.monotonic() + 30 * self.slow, self.end)
        try:
            with to.open("wb") as out:
                self.adb("exec-out", "screencap -p 2>/dev/null", to=out)
        except Late as e:
            print(f"no picture of page {self.asked}: {e}", flush=True)
        return to.name if to.stat().st_size else None

    def still_bar(self):
        """SystemUI's demo mode: a clock that stands, and no notifications."""
        demo = "am broadcast -a com.android.systemui.demo -e command"
        ways = ("enter", "clock -e hhmm 1200", "battery -e level 100 -e plugged false", "network -e wifi hide -e mobile hide", "notifications -e visible false")
        self.shell("settings put global sysui_demo_allowed 1; " + "; ".join(f"{demo} {w} > /dev/null" for w in ways), 60 * self.slow)

    def beats(self):
        said = re.findall(r"simee-soak-beat: #(\d+) (.*)", self.shell("logcat -d -s simee-soak-beat"))
        return next((what for number, what in reversed(said) if int(number) == self.asked), "no beat")

    def tries(self, n):
        """The app's page and nothing else, over and over, each from a new installation, as a round has it."""
        self.start()
        if self.args.sleepers and self.is_root:
            self.adb("push", self.args.sleepers, SLEEPERS, seconds=60)
            self.shell(f"chmod 755 {SLEEPERS}")
        try:
            self.still_bar()
        except Late as e:
            print(f"the status bar goes on: {e}", flush=True)
        self.braking, seen = True, False
        for self.round in range(1, n + 1):
            if time.monotonic() >= self.work_end:
                break
            # In seconds, on whatever arm: a page answers in about ten, or never.
            if self.install() and self.app("webview", self.args.wait / self.slow) and not seen:
                # The same look at a page that is done, to compare with.
                self.stuck("done")
                seen = True
            self.uninstall()
            self.rounds += 1
            self.write_run()

    def graphics(self, n):
        """Processes that start the graphics and end, a hundred at a time, on one boot."""
        if self.emu is None:
            self.start()
        if not self.install():
            raise Gone("the app can't be installed")
        self.batch(16)
        for _ in range(3):
            # Without them the whole boot counts for nothing, and adb can be away for a moment.
            if not self.planted:
                self.batch(6, plant=True)
        while self.started < n and time.monotonic() < self.work_end:
            if self.batch(min(100, n - self.started)) is False:
                raise Gone("the starts stopped")

    def batch(self, count, plant=False):
        """So many starts, or fewer: one that crashes or hangs ends them, for Android forgets a tombstone after 16 more processes."""
        first = PLANTED if plant else self.started + 1
        file, slow = f"files/starts-{first}", min(self.slow, 15)
        limit, lines = int(20 * slow), []
        start = f"am start -S -W -n {APP}/.Starts --ei first {first} --ei count {count} --ei wide {max(self.args.cores // 2, 1)}"
        start += f" --ei limit {limit} --ei spread {1000 + 1000 * min(int(self.slow), 6)} --el vulkan {self.sums['vulkan']} --el egl {self.sums['egl']}"
        start += " --ez plant true" if plant else " --ez on true" if self.crashed >= 12 else ""

        def look():
            said = self.shell(f"run-as {APP} cat {file}")
            whole = [line for line in said[: said.rfind("\n") + 1].splitlines() if line.startswith("{")]
            # What was seen stays seen if the next look comes to nothing.
            lines[:] = whole if len(whole) > len(lines) else lines
            return any(line.startswith('{"over"') for line in lines)

        def do():
            ok, note = started(self.shell(start))
            if not ok:
                return ok, note
            had, moved = 0, time.monotonic()
            while not look():
                if len(lines) > had:
                    had, moved = len(lines), time.monotonic()
                if time.monotonic() - moved > 3 * limit:
                    return False, f"no start in {3 * limit} s, after {had} of {count}"
                time.sleep(min(1 + self.slow / 2, 10))
            return True, f"from {first}"

        # The time is for all of them: a batch that goes on isn't stuck.
        began = time.monotonic()
        ok = self.step("plant" if plant else "starts", 1800, do)
        kinds = {}
        with (self.out / "starts.jsonl").open("a") as f:
            for line in lines:
                one = json.loads(line)
                if "over" in one:
                    self.sums = {k: one[k] or self.sums[k] for k in self.sums}
                    continue
                kinds[one["how"]] = kinds.get(one["how"], 0) + 1
                if not plant:
                    self.started = max(self.started, one["n"])
                f.write(json.dumps({"boot": self.boot, **one}) + "\n")
        print(f"  {kinds} in {time.monotonic() - began:.0f} s, {self.started} in all", flush=True)
        if set(kinds) - {"ok"}:
            self.until = min(time.monotonic() + 120 * min(self.slow, 6), self.end - 20)
            try:
                with (self.out / f"told-{first}.tar").open("wb") as to:
                    self.adb("exec-out", f"run-as {APP} tar -cf - files 2>/dev/null", to=to)
            except Late as e:
                print(f"what they were told: {e}", flush=True)
        try:
            self.shell(f"run-as {APP} sh -c 'rm -f files/told-* {file}'", seconds=30 * min(self.slow, 6))
        except Late as e:
            print(f"cleaning up: {e}", flush=True)
        if plant:
            self.planted = ok is True
        if not ok and not lines and not plant:
            # A number that may have been used isn't used again.
            self.started += count
        self.rounds += 1
        self.write_run()
        return ok

    def those(self):
        """The processes that a page needs, by what they are: WebView's GPU thread is one of the app's own."""
        found = {}
        for line in self.shell("ps -A -o PID,ARGS").splitlines():
            pid, _, args = line.strip().partition(" ")
            for what, name in (("page", "webview:sandboxed_process"), ("app", APP), ("surfaceflinger", "surfaceflinger"), ("composer", "graphics.composer")):
                if pid.isdigit() and name in args.split(" ")[0]:
                    found[what] = pid
        return found

    def stuck(self, why="stuck"):
        """What a page that hangs waits for, what sets it free, and where each thread is.

        First what disturbs nothing (sleepers.c). Then one thing after another that could wake a sleeper, the mildest first, until
        the page goes on. Stopping a process, or tracing it, has the kernel start its threads' system calls again: whoever slept on
        something that had come true already finds out. Whose restart helps is who had missed it.
        """
        self.until = min(time.monotonic() + (240 if self.is_root else 360), self.end - 20)
        path, those = self.path(f"{why}-{self.asked}"), {}

        def add(title, command, seconds=60):
            with path.open("ab") as to:
                to.write(f"==== {title}, at {self.now():.1f} s\n".encode())
                to.flush()
                self.adb("shell", command, to=to, seconds=seconds)

        try:
            those = self.those()
            print(f"{why} {self.asked}: {those}", flush=True)
            if why == "stuck" and not self.is_root:
                self.anr_stacks(path)
                return
            if self.hangs >= self.args.looks:
                # Enough to know the hang again.
                self.hangs += why == "stuck"
                if "app" in those:
                    add("stacks of the app", f"debuggerd -b {those['app']}")
                self.host_stacks(self.path(f"{why}-{self.asked}.host"))
                return
            counts = "cat /proc/interrupts; cat /proc/softirqs; cat /proc/timer_list"
            if self.is_root and self.args.sleepers:
                add("interrupts and timers, before", counts)
                add("sleepers", f"{SLEEPERS} 5 {' '.join(those.values())}")
                add("interrupts and timers, 5 s after", counts)
                add("binder", "cat /dev/binderfs/binder_logs/transactions")
            add("busy threads", "top -H -b -n 2 -d 3 -m 25")
            # Before anything touches the page: a tap that has no answer in time has Android kill the app.
            for what, pid in those.items():
                add(f"stacks of the {what}", f"debuggerd -b {pid}")
            self.host_stacks(self.path(f"{why}-{self.asked}.host"))
            if why == "stuck":
                for line in path.read_text(errors="replace").splitlines():
                    if line.startswith("SUSPECT"):
                        print(f"  {line}", flush=True)
                self.free(those)
        except Late as e:
            print(f"{why}: {e}", flush=True)

    def anr_stacks(self, to):
        """Where a user's build lets no shell trace an app: Android writes its stacks down once a tap has had no answer in time."""
        entries = "dumpsys dropbox --print data_app_anr"
        head = re.compile(r"(?m)^(?=\d{4}-\d\d-\d\d \d\d:\d\d:\d\d data_app_anr )")
        before = len(head.findall(self.shell(entries)))
        self.shell("input tap 200 400")
        # 5 s, stretched ten times on a slow CPU, and then as long again to write them.
        until = min(time.monotonic() + 200, self.until)
        while time.monotonic() < until:
            time.sleep(5)
            said = head.split(self.shell(entries))
            if len(said) - 1 > before and f"Process: {APP}" in said[-1]:
                to.write_text(said[-1])
                return
        print(f"stuck {self.asked}: Android didn't write down where the app is", flush=True)

    def host_stacks(self, to):
        """Where emu's own threads are, the renderer's among them. It stops emu for some seconds, so it comes last."""
        cmd = ["sudo", "-n", "gdb", "-p", str(self.emu.pid), "-batch", "-nx", "-ex", "set pagination off", "-ex", "info sharedlibrary"]
        try:
            with to.open("wb") as out:
                subprocess.run([*cmd, "-ex", "thread apply all bt 16"], stdin=subprocess.DEVNULL, stdout=out, stderr=out, timeout=150)
        except (OSError, subprocess.TimeoutExpired) as e:
            print(f"no stacks of emu: {e}", flush=True)
        self.still_runs("a look at emu's threads")

    def free(self, those):
        """Which of the things that can wake a sleeper has the page go on."""

        def answered():
            return bool(answer(self.shell("logcat -d -s simee-soak"), self.asked))

        def state():
            beat = self.beats()
            frames = re.search(r"frame (\d+)", beat)
            return int(frames[1]) if frames else -1, beat

        whom = [(w, p) for w, p in those.items()]
        ways = [("nothing, 5 s more", "sleep 1"), ("a tap", "input tap 200 400")]
        ways += [(f"SIGCONT to the {w}", f"kill -CONT {p}") for w, p in whom]
        stop = [(f"a stop and go of the {w}", f"kill -STOP {p}; sleep 0.3; kill -CONT {p}") for w, p in whom]
        trace = [(f"debuggerd on the {w}", f"debuggerd -b {p} > /dev/null") for w, p in whom]
        self.hangs += 1
        ways += stop + trace if self.hangs % 2 else trace + stop
        done, (frames, beat) = answered(), state()
        out = {"boot": self.boot, "try": self.asked, "answered": done, "before": beat, "freed": None}
        for way, command in ways:
            self.shell(command)
            time.sleep(4)
            now, beat = state()
            if now > frames or answered() != done:
                out |= {"freed": way, "after": beat}
                break
            # Its script had stopped as well, and goes on.
            if beat != out["before"] and out["before"] == "no beat":
                out |= {"freed": way, "after": beat}
                break
        print(f"  freed by: {out['freed']}; {out['before']} before, {beat} at the end", flush=True)
        with (self.out / "hangs.jsonl").open("a") as f:
            f.write(json.dumps(out) + "\n")

    def rotate(self):
        if self.fixed or not self.installed:
            self.note("rotate", None, 0, "this screen doesn't turn" if self.fixed else "the app isn't installed")
            return None

        def do():
            ok, note = self.ask("idle", 60)
            if not ok:
                return ok, note
            first = shape(self.shell("dumpsys window displays"))
            if not first or first[0] == first[1]:
                return None, f"the display is {first}"
            for turn, want in ((1, first[::-1]), (0, first)):
                self.shell(f"settings put system accelerometer_rotation 0; settings put system user_rotation {turn}")
                while (now := shape(self.shell("dumpsys window displays"))) != want:
                    if time.monotonic() > self.until:
                        return False, f"rotation {turn}: the display is {now}, not {want}"
                    time.sleep(0.5)
            return True, f"{first[0]}x{first[1]} and back"

        return self.step("rotate", 60, do)

    def files(self):
        """Bytes that the guest writes and reads back from its disk, that adb carries both ways, and that outlive a reboot."""

        def summed(path):
            m = re.match(r"([0-9a-f]{64}) ", self.shell(f"sha256sum {path}"))
            if not m:
                raise ValueError(f"no checksum of {path}")
            return m[1]

        def do():
            if self.kept and (now := summed(KEPT)) != self.kept:
                return False, f"a file kept since an earlier round changed: {self.kept[:12]} is {now[:12]}"
            path = "/data/local/tmp/soak.file"
            forget = "sync; echo 3 > /proc/sys/vm/drop_caches" if self.is_root else "sync"
            self.shell(f"dd if=/dev/urandom of={path} bs=1048576 count=16 conv=fsync 2>/dev/null")
            first = summed(path)
            self.shell(forget)
            if (now := summed(path)) != first:
                return False, f"16 MiB came back different from the disk: {first[:12]} is {now[:12]}"
            if not self.kept:
                self.shell(f"cp {path} {KEPT}; sync")
                self.kept = first
            data, here, back = os.urandom(4 * MIB), self.out / "push", self.out / "pull"
            here.write_bytes(data)
            try:
                for args in (("push", str(here), path), ("pull", path, str(back))):
                    code, said = self.adb(*args)
                    if code:
                        return False, f"adb {args[0]}: {last_line(said)}"
                if hashlib.sha256(back.read_bytes()).digest() != hashlib.sha256(data).digest():
                    return False, "4 MiB came back different from adb"
            finally:
                here.unlink()
                back.unlink(missing_ok=True)
            self.shell(f"rm {path}")
            return True, "16 MiB on the disk, 4 MiB over adb"

        return self.step("files", 60, do)

    def press(self):
        """One round with too little memory: what is started stays, and what runs in the background is ended for what comes next."""
        self.round = self.rounds + 1
        if not self.apps:
            self.find_apps()
        came = [self.install()]
        if self.installed and not self.planted:
            self.plant()
        for turn in range(3):
            for n in range(3):
                if self.apps:
                    came.append(self.launch(self.apps[((self.round - 1) * 9 + turn * 3 + n) % len(self.apps)], stays=True))
            came.append(self.app("press", 90))
            self.trim()
        came += [self.launch(self.settings or "com.android.settings/.Settings"), self.files()]
        if self.installed:
            came.append(self.uninstall())
        self.round_over(came)

    def trim(self):
        """Asks what is in the background to give memory back, for which it collects."""

        def do():
            names = "ps -A -o NAME | grep -E '^(com|android)[.]' | sort -u"
            said = self.shell(f"n=0; for p in $({names}); do cmd activity send-trim-memory $p COMPLETE > /dev/null 2>&1 && n=$((n+1)); done; echo $n")
            return True, f"{said.strip()} processes"

        return self.step("trim", 60, do)

    def use(self):
        """One round. Its steps depend on nothing that an earlier one did, but for the app's installation."""
        self.round = self.rounds + 1
        if not self.apps:
            self.find_apps()
        at = (self.round - 1) * 2 % max(len(self.apps), 1)
        came = [self.launch(self.settings or "com.android.settings/.Settings")]
        came += [self.launch(c) for c in (self.apps * 2)[at : at + min(2, len(self.apps))]]
        came.append(self.install())
        if self.installed and not self.planted:
            self.plant()
        came.append(self.rotate())
        came += [self.app("webview", 90), self.app("sound", 45), self.app("camera", 60)]
        came.append(self.files())
        if self.installed:
            came.append(self.uninstall())
        self.round_over(came)

    def round_over(self, came):
        self.collect()
        if time.monotonic() >= self.work_end:
            return
        self.rounds += 1
        self.write_run()
        if True not in came:
            self.note("shell", False, 0, "adb answers, but nothing worked in this round")
            raise Gone("nothing works")
        if self.kind == "check":
            # Its boots take most of an hour, and say nothing about use.
            return
        left, past = self.work_end - time.monotonic(), self.now() / self.total
        if left < 1.5 * self.boot_took:
            return
        if not self.restarted and past > 0.6:
            self.restarted = True
            self.dropbox()
            self.stop()
        elif self.round % (25 if self.args.pressure else 5) == 0 or (not self.rebooted and not self.args.pressure and past > 0.3):
            self.reboot()

    def collect(self):
        """Pulls tombstones and ANR traces that weren't there before. The disk keeps them over boots, so each is known by its time."""
        if not self.is_root:
            return
        before, self.until = self.until, min(time.monotonic() + 60 * min(self.slow, 3), self.end - 20)
        try:
            for line in self.shell("stat -c '%Y %s %n' /data/tombstones/* /data/anr/* 2>/dev/null").splitlines():
                m = re.fullmatch(r"(\d+) \d+ (/data/(tombstones|anr)/([\w.-]+))", line.strip())
                if not m or m[4].endswith(".pb") or self.seen.get(m[2]) == m[1] or len(self.seen) > 300:
                    continue
                folder = self.out / m[3]
                folder.mkdir(exist_ok=True)
                to = folder / f"{self.boot}-{m[4]}"
                # A tombstone's name comes round again.
                n = 2
                while to.exists():
                    to, n = folder / f"{self.boot}-{m[4]}.{n}", n + 1
                self.adb("pull", m[2], str(to))
                self.seen[m[2]] = m[1]
        except Late as e:
            print(f"collecting: {e}", flush=True)
        finally:
            self.until = before

    def dropbox(self):
        self.until = self.end - 20
        for what, command in (("dropbox", "dumpsys dropbox --print | head -c 4000000"), ("dmesg", "dmesg")):
            try:
                with self.path(what).open("wb") as to:
                    self.adb("shell", command, to=to, seconds=60 if self.slow > 1 else 30)
            except Late as e:
                print(f"{what}: {e}", flush=True)

    def one_boot(self, last):
        """A start that has to give a device which launches an app and has its files, and a clean stop."""
        self.round = self.rounds + 1
        self.start()
        self.find_apps()
        self.launch(self.settings or "com.android.settings/.Settings")
        self.files()
        self.collect()
        if last or self.round % 10 == 0:
            self.dropbox()
        self.stop()

    # Beside the steps: samples, logcat's older parts, and the brake of kvm@N.

    def keep_logcat(self):
        """emu rolls logcat over to `.1` and drops what was there: a second name keeps each part, .001 the first."""
        for rolled in self.out.glob("boot-*.logcat.1"):
            kept = sorted(self.out.glob(f"{rolled.stem}.[0-9][0-9][0-9]"))
            if not any(k.samefile(rolled) for k in kept):
                os.link(rolled, rolled.with_suffix(f".{len(kept) + 1:03}"))

    def beside(self):
        minutes = self.args.minutes or 0
        every, noted, tried, moved, slowed = (60 if minutes >= 60 else 20), -1e9, -1e9, None, set()
        with (self.out / "samples.tsv").open("w") as f:
            f.write("t\tboot\tround\tram_mib\tother_mib\tthreads\tfiles\tcpu_s\tcode_mib\n")
        while not self.over.wait(0.5):
            emu = self.emu
            if emu is None or emu.poll() is not None:
                continue
            self.keep_logcat()
            # It ends with a reboot of the guest.
            if (by := self.logcat_by) is not None and by.poll() is not None and time.monotonic() - tried > 5:
                tried = time.monotonic()
                self.follow_logcat()
            proc = Path(f"/proc/{emu.pid}")
            try:
                if self.percent and self.braking:
                    moved = self.brake(proc, moved, slowed)
                if time.monotonic() - noted >= every:
                    noted = time.monotonic()
                    ram, other, code = held((proc / "smaps").read_text())
                    fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
                    cpu = (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
                    counts = [len(os.listdir(proc / d)) for d in ("task", "fd")]
                    row = [round(self.now()), self.boot, self.round or 0, ram, other, *counts, round(cpu), code]
                    with (self.out / "samples.tsv").open("a") as f:
                        f.write("\t".join(map(str, row)) + "\n")
            except (OSError, IndexError, subprocess.CalledProcessError) as e:
                # emu ended while it was looked at.
                if emu.poll() is None:
                    print(f"sampling: {e}", flush=True)

    def brake(self, proc, moved, slowed):
        """Gives each vCPU's thread, and no other, its share of a CPU. A guest reboot starts new threads."""
        if self.whole:
            # All of emu, its renderer and its devices too, gets what its vCPUs would.
            if moved != proc.name:
                group = Path("/sys/fs/cgroup/soak-all")
                if not group.exists():
                    subprocess.run(["sudo", "mkdir", str(group)], check=True)
                root(group / "cpu.max", quota(self.percent * self.args.cores))
                root(group / "cgroup.procs", proc.name)
                print(f"emu has {self.percent * self.args.cores}% of a CPU", flush=True)
            return proc.name
        for task in (proc / "task").iterdir():
            name = (task / "comm").read_text().strip()
            if not re.fullmatch(r"vcpu\d+", name) or task.name in slowed:
                continue
            group = Path("/sys/fs/cgroup") / f"soak-{name}"
            if not group.exists():
                subprocess.run(["sudo", "mkdir", str(group)], check=True)
                root(group / "cgroup.type", "threaded")
            root(group / "cpu.max", quota(self.percent))
            if moved != proc.name:
                root("/sys/fs/cgroup/cgroup.procs", proc.name)
                moved = proc.name
            root(group / "cgroup.threads", task.name)
            slowed.add(task.name)
            print(f"{name} has {self.percent}% of a CPU", flush=True)
        return moved

    def run(self):
        """True if at least one boot completed."""
        if not self.provision():
            return False
        # An SDK without adb gets it with the image.
        subprocess.run([self.adb_bin, "start-server"], check=True, timeout=60)
        self.start_clock()
        self.write_run()
        threading.Thread(target=self.beside, daemon=True).start()
        asked, failed = self.args.boots, 0
        while time.monotonic() < self.work_end and failed < 5 and (not asked or self.boot < asked):
            try:
                if self.args.tries:
                    self.tries(self.args.tries - self.rounds)
                    break
                if self.args.starts:
                    self.graphics(self.args.starts)
                    break
                if asked:
                    self.one_boot(self.boot + 1 == asked)
                    self.rounds += 1
                    self.write_run()
                elif self.emu is None:
                    self.start()
                elif self.args.pressure:
                    self.press()
                else:
                    self.use()
                failed = 0
            except Gone as e:
                # Five in a row that get nowhere: more of them would say nothing new.
                failed += 1
                print(f"boot {self.boot} is lost: {e}", flush=True)
                self.lost(str(e))
        self.round = None
        if not asked and not self.args.tries and not self.args.starts:
            for what, done in (("reboot", self.rebooted), ("stop", self.restarted)):
                if not done:
                    self.note(what, None, 0, "no time for one in this run")
        if self.emu is not None:
            # A hang that the end cut off had no verdict yet.
            if self.answers(60) is None and self.emu.poll() is None:
                self.note("shell", False, 60, "no answer from adb at the end")
                self.threads("the end")
            else:
                self.collect()
                self.dropbox()
            self.stop()
        return self.booted > 0


def main():
    parse = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parse.add_argument("--emu", required=True)
    parse.add_argument("--app", required=True)
    parse.add_argument("--out", required=True)
    parse.add_argument("--arm", required=True)
    parse.add_argument("--image", default="36:default")
    parse.add_argument("--cores", type=int, default=1)
    parse.add_argument("--memory", type=int, default=4096)
    parse.add_argument("--shard", type=int, default=1)
    parse.add_argument("--store", choices=("on", "off"), default="on", help="Google's, on the images that have it")
    much = parse.add_mutually_exclusive_group(required=True)
    much.add_argument("--minutes", type=int)
    much.add_argument("--boots", type=int)
    much.add_argument("--tries", type=int, help="of the app's page alone, on one boot")
    much.add_argument("--starts", type=int, help="of the graphics, by a process each, on one boot")
    parse.add_argument("--wait", type=int, default=90, help="seconds that a page of --tries may take")
    parse.add_argument("--looks", type=int, default=100, help="of the pages that hang on a boot, how many are looked into; of the others, only where the app and emu are")
    parse.add_argument("--sleepers", help="sleepers.c, built: looks at a page of --tries that hangs")
    parse.add_argument("--pressure", action="store_true", help="little memory, and much to collect")
    parse.add_argument("--crash", action="store_true", help="the app crashes once more than is owned up to: the checker has to fail this")
    parse.add_argument("--most", type=int, default=330, help="minutes that --boots, --tries or --starts may take")
    args = parse.parse_args()
    if not re.fullmatch(r"(soft|interpreter|check(@[1-9]\d?)?|qemu|kvm(@[1-9]\d?(all)?)?)(\+[1-8]cpu)?(\+\d{4,5}mb)?(\+ref[2-9])?(\+fork[1-9])?", args.arm):
        parse.error("--arm: soft, interpreter, check, check@<runs>, qemu, kvm, kvm@<percent> or kvm@<percent>all")
    if (args.minutes or args.boots or args.tries or args.starts or 0) < 1:
        parse.error("--minutes, --boots, --tries or --starts: at least 1")
    # Before anything is started or written: it isn't for a developer's Mac, nor beside another emulator.
    if (platform.system(), platform.machine()) != ("Linux", "x86_64"):
        sys.exit("x86-soak.py runs on x86-64 Linux only")
    if missing := [v for v in ("ANDROID_HOME", "ANDROID_AVD_HOME") if not os.environ.get(v)]:
        sys.exit(f"set {' and '.join(missing)}")
    with socket.socket() as s:
        if s.connect_ex(("127.0.0.1", PORT)) == 0:
            sys.exit(f"something listens on port {PORT}: another emulator?")
    Path(args.out).mkdir(parents=True, exist_ok=True)
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    soak = Soak(args)
    soak.write_run()
    good = False
    try:
        try:
            good = soak.run()
        except Wrong as e:
            print(f"stopped: {e}", flush=True)
        soak.over.set()
        soak.write_run(round(time.time()))
    finally:
        # `ended` stays null here if something ended the script itself.
        soak.over.set()
        soak.kill()
        avd = Path(os.environ["ANDROID_AVD_HOME"]) / f"{soak.avd}.avd"
        shutil.rmtree(avd, ignore_errors=True)
        avd.with_suffix(".ini").unlink(missing_ok=True)
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
