#!/usr/bin/env python3
"""The benchmark in use of `.github/workflows/x86-use.yml`, whose header says how to start it: `x86-use.py <part>`.

Boots every arm in turn, the order alternating, and does in each boot what the part says; one table after each round.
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
from pathlib import Path

HOME = Path(os.environ["ANDROID_HOME"])
ADB = str(HOME / "platform-tools/adb")
AVDS = Path(os.environ["ANDROID_AVD_HOME"])
SERIAL = "emulator-5554"
OUT = Path("out").resolve()
BIN = Path("bins").resolve()
APKS = Path("apks").resolve()
TICK = os.sysconf("SC_CLK_TCK")
PLAYGROUND = "dev.jasonpearson.automobile.playground/.MainActivity"
SETTINGS = "com.android.settings/.Settings"
FIXTURE = "dev.jasonpearson.automobile.killprofilefixture"
BOOT_LIMIT = 900
HERTZ = 499
# How each arm is started, whether it may open /dev/kvm, and the line in which emu says what runs the guest's CPU.
ARMS = {
    "qemu": ({"EMU_X86_BOARD": "qemu"}, ["-accel", "off"], False, r"guest CPU on TCG"),
    "soft": ({"EMU_X86_BOARD": "soft"}, [], False, r"guest CPU i[ns] simee's own x86-64 CPU"),
    "kvm": ({"EMU_X86_BOARD": "native"}, [], True, r"guest CPU on KVM"),
    # QEMU, its CPU without what simee's own doesn't offer the guest.
    "qemu-plain": ({"EMU_X86_BOARD": "qemu"}, ["-accel", "off"], False, r"guest CPU on TCG"),
    # Counts why blocks were left and what was interpreted, and is slower for it.
    "soft-count": ({"EMU_X86_BOARD": "soft", "EMU_X86_COUNT": "1"}, [], False, r"guest CPU i[ns] simee's own x86-64 CPU"),
}
HIDDEN = "avx avx2 fma f16c bmi1 bmi2 movbe abm rdrand rdseed adx vaes pclmulqdq sse4a xsave xsaveopt".split()


def arm_of(arm):
    """How `arm` is started, and its emu. `soft-NAME` is the emu that the setting `emus` built from another branch,
    and `soft-NAME+N` the same with `EMU_X86_SHARED=N`. With `soft-count...` it counts."""
    arm, _, runs = arm.partition("+")
    emu = BIN / f"emu-{arm.removeprefix('soft-')}"
    if arm in ARMS and not (arm == "soft-count" and emu.exists()):
        return *ARMS[arm], BIN / "emu"
    env = {"EMU_X86_BOARD": Path(f"{emu}.board").read_text().strip(), "EMU_X86_CPU": "soft"}
    if arm.startswith("soft-count"):
        env["EMU_X86_COUNT"] = "1"
    if runs:
        env["EMU_X86_SHARED"] = runs
    return env, [], False, ARMS["soft"][3], emu


def plain_qemu(on):
    """Puts a program before QEMU that hides `HIDDEN` from the guest, or takes it away again."""
    for real in Path(os.environ["ANDROID_HOME"]).glob("simee/qemu/*/bin/qemu-system-x86_64"):
        kept = real.with_name("qemu-system-x86_64.kept")
        if on and not kept.exists():
            real.rename(kept)
            less = "".join(f",-{f}" for f in HIDDEN)
            real.write_text(f'#!/bin/bash\nfor a; do shift; [[ $a == max,* ]] && a+="{less}"; set -- "$@" "$a"; done\nexec "{kept}" "$@"\n')
            real.chmod(0o755)
        elif not on and kept.exists():
            kept.replace(real)


def say(text):
    print(f"[{time.strftime('%H:%M:%S')}] {text}", flush=True)


def adb(*args, timeout=600, check=True):
    got = subprocess.run([ADB, "-s", SERIAL, *args], capture_output=True, text=True, errors="replace", timeout=timeout)
    if check and got.returncode:
        raise RuntimeError(f"adb {' '.join(args)[:120]}: exit {got.returncode}: {(got.stderr or got.stdout).strip()[-300:]}")
    return got.stdout.replace("\r", "")


def shell(command, **more):
    return adb("shell", command, **more)


def children(pid):
    """A process and all below it."""
    found, queue = [], [pid]
    while queue:
        at = queue.pop()
        found.append(at)
        for task in Path(f"/proc/{at}/task").glob("*/children"):
            try:
                queue += [int(p) for p in task.read_text().split()]
            except OSError:
                pass
    return found


def cpu_seconds(pid):
    total = 0
    for at in children(pid):
        try:
            fields = Path(f"/proc/{at}/stat").read_text().rpartition(")")[2].split()
            total += int(fields[11]) + int(fields[12])
        except OSError:
            pass
    return total / TICK


def memory(pid):
    """MB of all processes: proportional set size, and the sum of the resident sets' peaks."""
    pss = peak = 0
    for at in children(pid):
        try:
            pss += int(re.search(r"(?m)^Pss: +(\d+)", Path(f"/proc/{at}/smaps_rollup").read_text())[1])
            peak += int(re.search(r"(?m)^VmHWM:\s+(\d+)", Path(f"/proc/{at}/status").read_text())[1])
        except (OSError, TypeError):
            pass
    return pss / 1024, peak / 1024


def steal():
    fields = Path("/proc/stat").read_text().split("\n", 1)[0].split()
    return int(fields[8]) / TICK


def kvm(usable):
    """Takes /dev/kvm's rights away, or gives them back, and says what an open of it answers."""
    if Path("/dev/kvm").exists():
        subprocess.run(["sudo", "chmod", "0666" if usable else "0000", "/dev/kvm"], check=True)
    try:
        os.close(os.open("/dev/kvm", os.O_RDWR))
        answer = "opens"
    except OSError as e:
        answer = e.strerror
    if (answer == "opens") != usable:
        sys.exit(f"/dev/kvm: {answer}, wanted usable={usable}")
    return answer


class Api:
    """One kept connection to `simee serve`."""

    def __init__(self, simee):
        self.path = f"{os.environ['RUNNER_TEMP']}/s.sock"
        Path(self.path).unlink(missing_ok=True)
        self.log = (OUT / "serve.log").open("ab")
        self.serve = subprocess.Popen([simee, "serve"], env={**os.environ, "SIMEE_SOCKET": self.path}, stdout=self.log, stderr=self.log)
        for _ in range(200):
            if Path(self.path).exists():
                break
            time.sleep(0.05)
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.settimeout(300)
        self.socket.connect(self.path)
        self.lines = self.socket.makefile("rb", buffering=1 << 20)
        self.n = 0

    def __call__(self, method, **params):
        self.n += 1
        self.socket.sendall((json.dumps({"id": self.n, "method": method, "params": {"device": "bench", **params}}) + "\n").encode())
        while True:
            line = self.lines.readline()
            if not line:
                raise RuntimeError(f"{method}: the server hung up")
            got = json.loads(line)
            if got.get("id") == self.n and "ok" in got:
                break
        if not got["ok"]:
            raise RuntimeError(f"{method}: {json.dumps(got)[:300]}")
        return got["result"]

    def close(self):
        self.socket.close()
        self.serve.send_signal(signal.SIGINT)
        try:
            self.serve.wait(20)
        except subprocess.TimeoutExpired:
            self.serve.kill()
            self.serve.wait()


class Use:
    def __init__(self, part):
        self.part = part
        self.set = json.loads(os.environ["SETTINGS"])
        self.arms = self.set["arms"].split()
        self.rounds = int(self.set["rounds"])
        self.cpus = 4
        self.samples, self.notes, self.broken = [], {}, []
        self.round = 0
        # Before each row's name.
        self.about_row = ""
        OUT.mkdir(exist_ok=True)

    # What was measured.

    def add(self, arm, what, value):
        what = self.about_row + what
        self.samples.append((self.round, arm, what, value))
        with (OUT / "samples.tsv").open("a") as to:
            to.write(f"{self.round}\t{arm}\t{what}\t{value}\n")
        say(f"{self.round} {arm} | {what} = {value if isinstance(value, str) else format(value, '.4g')}")

    def note(self, arm, what, text):
        self.notes.setdefault(what, {}).setdefault(arm, {}).setdefault(text, 0)
        self.notes[what][arm][text] += 1

    def trying(self, arm, what, step):
        """A step that fails is a finding, and the next one still runs."""
        try:
            return step()
        except Exception as e:  # noqa: BLE001
            text = f"{type(e).__name__}: {str(e)[:300]}"
            self.broken.append((self.round, arm, what, text))
            say(f"BROKEN {self.round} {arm} {what}: {text}")
            return None

    def times(self, arm, what, n, step):
        """The median of n calls in ms, after one that isn't counted."""

        def all_of_them():
            each = []
            for i in range(n + 1):
                began = time.perf_counter()
                step()
                if i:
                    each.append((time.perf_counter() - began) * 1000)
            self.add(arm, what, statistics.median(each))

        self.trying(arm, what, all_of_them)

    def table(self):
        text = [f"## {self.part}, {self.round} rounds, on {cpu_model()}, {os.cpu_count()} CPUs", ""]
        text += ["Median, and in parentheses each round. `soft` is simee's own CPU, `qemu` patched QEMU without KVM.", ""]
        text += ["| | " + " | ".join(self.arms) + " | soft / qemu | |", "|---" * (len(self.arms) + 3) + "|"]
        rows = dict.fromkeys(w for _, _, w, _ in self.samples)
        for what in rows:
            got = {a: [v for _, arm, w, v in self.samples if arm == a and w == what] for a in self.arms}
            mid = {a: statistics.median(v) for a, v in got.items() if v}
            cells = [f"{mid[a]:.4g} ({', '.join(f'{v:.4g}' for v in got[a])})" if a in mid else "none" for a in self.arms]
            ratio, spread = "", ""
            if mid.get("qemu") and "soft" in mid:
                ratio = f"{mid['soft'] / mid['qemu']:.2f}"
                apart = min(got["soft"]) > max(got["qemu"]) or max(got["soft"]) < min(got["qemu"])
                spread = "" if apart else "overlaps"
            text.append(f"| {what} | " + " | ".join(cells) + f" | {ratio} | {spread} |")
        for what, arms in self.notes.items():
            text += ["", f"**{what}**", ""]
            text += [f"- {a}: " + "; ".join(f"{t} (x{n})" if n > 1 else t for t, n in found.items()) for a, found in arms.items()]
        text += ["", "**What didn't work**", ""]
        text += [f"- round {r}, {a}, {w}: {t}" for r, a, w, t in self.broken] or ["- nothing"]
        (OUT / "table.md").write_text("\n".join(text) + "\n")
        print("\n=== TABLE", *text, "=== END", sep="\n", flush=True)
        if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
            Path(summary).write_text("\n".join(text) + "\n")

    # Boots.

    def disk(self, kept):
        shutil.rmtree(AVDS / "bench.avd", ignore_errors=True)
        subprocess.run(["cp", "-a", "--sparse=always", AVDS / f"bench.{kept}", AVDS / "bench.avd"], check=True)
        # What the last boot left to write back isn't this one's to pay for.
        subprocess.run(["sync"], check=True)

    def boot(self, name, arm, more=()):
        """Starts `emu` and waits for a completed boot; seconds from its start, or None."""
        env, args, usable, says, emu = arm_of(arm)
        plain_qemu(arm == "qemu-plain")
        answer = kvm(usable)
        self.log, self.logcat = OUT / f"{name}.log", OUT / f"{name}.logcat"
        cmd = [str(emu), "-avd", "bench", "-port", "5554", *args, *more, "-cores", str(self.cpus), "-no-window", "-no-audio", "-no-boot-anim"]
        cmd += ["-no-snapshot-save", "-profile", "full", "-verbose", "-show-kernel", "-logcat-output", str(self.logcat)]
        self.cpu_began, self.steal_began = None, steal()
        with self.log.open("wb") as to:
            self.began = time.monotonic()
            self.emu = subprocess.Popen(cmd, stdout=to, stderr=to, env={**os.environ, **env})
        self.completed = None
        if started := getattr(self, "started", None):
            # `perf` follows the threads there are: before the vCPU's own there is nothing to see.
            until = time.monotonic() + 30
            while not self.has_vcpu() and time.monotonic() < until:
                time.sleep(0.05)
            started()
        while time.monotonic() - self.began < BOOT_LIMIT and self.emu.poll() is None:
            if b"emu: boot completed in" in self.log.read_bytes():
                self.completed = time.monotonic()
                break
            time.sleep(0.05)
        text = self.log.read_text(errors="replace")
        line = next((x.strip() for x in text.splitlines() if "guest CPU" in x), "no line about the CPU")
        if over := re.search(r"emu: gfxstream renderer.*passed over.*", text):
            sys.exit(f"{name}: another renderer than the one this build pins: {over[0][:400]}")
        if found := re.search(r"emu: gfxstream renderer from \S+", text):
            self.note(arm, "Host: renderer", found[0])
        held = []
        for pid in children(self.emu.pid) if self.emu.poll() is None else ():
            for fd in Path(f"/proc/{pid}/fd").glob("*"):
                try:
                    held.append(os.readlink(fd))
                except OSError:
                    pass
        opened = sum("kvm" in h for h in held)
        say(f"{name}: CPU: {line} | open of /dev/kvm: {answer} | KVM files the processes hold: {opened}")
        if not re.search(says, line) or bool(opened) != usable:
            sys.exit(f"{name}: this isn't the CPU that {arm} is about")
        self.note(arm, "The guest's CPU, as emu says", f"{line}; /dev/kvm: {answer}, {opened} KVM files held")
        if self.completed is None:
            say("\n".join(x[:300] for x in text.splitlines()[-40:]))
            self.broken.append((self.round, arm, f"{name}: boot", "not completed"))
            return None
        return self.completed - self.began

    def until(self, pattern, limit):
        """Seconds from emu's start to a line of logcat, as the host sees it."""
        end = time.monotonic() + limit
        while time.monotonic() < end and self.emu.poll() is None:
            if self.logcat.exists() and re.search(pattern, self.logcat.read_bytes()):
                return time.monotonic() - self.began
            time.sleep(0.1)
        return None

    def cores(self, seconds):
        before, at = cpu_seconds(self.emu.pid), time.monotonic()
        time.sleep(seconds)
        return (cpu_seconds(self.emu.pid) - before) / (time.monotonic() - at)

    def quiet(self, arm, limit=300):
        """Waits until all processes together used less than a core for 15 s, and says how long after a completed boot that began."""
        calm = 0
        while time.monotonic() - self.completed < limit:
            calm = calm + 1 if self.cores(5) < 1.0 else 0
            if calm == 3:
                break
        self.add(arm, "from a completed boot until it uses less than a core, s", time.monotonic() - self.completed - 15 * (calm == 3))

    def stop(self, arm):
        began = time.monotonic()
        if self.emu.poll() is None:
            subprocess.run([ADB, "-s", SERIAL, "emu", "kill"], capture_output=True, timeout=30)
        for sig in (None, signal.SIGINT, signal.SIGKILL):
            if sig and self.emu.poll() is None:
                self.emu.send_signal(sig)
            try:
                self.emu.wait(45)
                break
            except subprocess.TimeoutExpired:
                self.broken.append((self.round, arm, "stop", f"still there 45 s after {sig.name if sig else 'emu kill'}"))
        self.add(arm, "to stop, s", time.monotonic() - began)
        text, said = self.log.read_text(errors="replace"), self.logcat.read_text(errors="replace") if self.logcat.exists() else ""
        for what, pattern, where in (
            ("ANRs", r"ActivityManager: ANR in (\S+)", said),
            ("Crashes", r"(?:FATAL EXCEPTION.*|Fatal signal \d+ \(\w+\).*?\(([^()]*)\)$|>>> (\S+) <<<)", said),
            ("The kernel's trouble", r"(?m)^.*?\] ?(.*(?:unstable|soft lockup|rcu.*stall|Oops|BUG:|hung task|blocked for more).*)$", text),
            ("emu's trouble", r"(?m)^(emu: .*(?:fault|panick|overr|failed|error|unsupported|isn't available).*)$", text),
        ):
            for m in re.finditer(pattern, where):
                self.note(arm, what, re.sub(r"\d{3,}", "#", next((g for g in m.groups() if g), m[0])).strip()[:160])
        if ours := re.search(r"simee's own x86-64 CPU: vcpu0.*", text):
            (OUT / f"{self.log.stem}.counters").write_text(ours[0] + "\n")
        for what in "blocks", "copied", "shared", "promoted", "lookups", "entries":
            if each := re.findall(rf"vcpu\d+ Counters {{[^}}]*?\b{what}: (\d+)", text):
                self.add(arm, f"all vCPUs' counters at the end of {self.log.stem[-5:]}: {what}, thousands", sum(map(int, each)) / 1000)

    def about(self, arm):
        """What the guest itself sees, once each boot."""

        def ask():
            host, guest = time.monotonic(), float(shell("cut -d' ' -f1 /proc/uptime"))
            self.clock = (host, guest)
            self.note(arm, "Guest: clock source", shell("su 0 cat /sys/devices/system/clocksource/clocksource0/current_clocksource").strip())
            self.note(arm, "Guest: ro.hw_timeout_multiplier", shell("getprop ro.hw_timeout_multiplier").strip() or "unset")
            self.note(arm, "Guest: CPU flags", shell("grep -m1 flags /proc/cpuinfo | cut -d: -f2").strip())
            self.note(arm, "Guest: CPUs, memory", shell("nproc; grep MemTotal /proc/meminfo").replace("\n", " ").strip())
            self.note(arm, "Guest: renderer", shell("dumpsys SurfaceFlinger | grep -m1 -i 'GLES:'").strip()[:200])

        self.trying(arm, "asking the guest", ask)

    def compares(self):
        """Where ART's library, bionic and the boot image's compiled code have a repeated compare or scan."""
        files = shell("ls /apex/com.android.art/lib64/libart.so /apex/com.android.runtime/lib64/bionic/libc.so; find /system/framework /apex/com.android.art/javalib /data/misc/apexdata/com.android.art -name '*.oat' -path '*x86_64*' 2>/dev/null", check=False).split()
        objdump = max(Path("/usr/local/lib/android/sdk/ndk").glob("*/toolchains/llvm/prebuilt/linux-x86_64/bin/llvm-objdump"))
        for file in files:
            here = OUT / "code.so"
            adb("pull", file, str(here))
            text = subprocess.run([str(objdump), "-d", "--no-show-raw-insn", str(here)], capture_output=True, text=True, errors="replace").stdout
            here.unlink()
            found, symbol, before = {}, "", ""
            for line in text.splitlines():
                if line.endswith(">:"):
                    symbol = line.split("<", 1)[-1][:-2]
                # The prefix may have a line of its own.
                if re.search(r"\b(cmps|scas)[bwlq]\b", line) and re.search(r"\brepn?[ez]?\b", before + line):
                    what = " ".join(re.sub(r"^\s*[0-9a-f]+:", "", x).strip() for x in (before, line) if "rep" in x or x is line)
                    at = found.setdefault(re.sub(r"\s+", " ", what), {})
                    at[symbol] = at.get(symbol, 0) + 1
                before = line
            say(f"repeated compares in {file}: " + ("; ".join(f"{w}: {sum(v.values())} ({', '.join(list(v)[:6])})" for w, v in found.items()) or "none"))

    def drift(self, arm):
        def ask():
            host, guest = time.monotonic(), float(shell("cut -d' ' -f1 /proc/uptime"))
            self.add(arm, "the guest's clock against the host's, %", 100 * (guest - self.clock[1]) / (host - self.clock[0]))

        self.trying(arm, "the guest's clock", ask)

    def screen(self, arm, name):
        """The screen is drawn: a PNG of one color is small."""

        def shot():
            png = OUT / f"{name}.png"
            subprocess.run([str(BIN / "simee"), "screenshot", "bench", str(png)], check=True, capture_output=True, timeout=60)
            if png.stat().st_size < 20000:
                raise RuntimeError(f"a screenshot of {png.stat().st_size} bytes")

        self.trying(arm, "a drawn screen", shot)

    # The parts.

    def prepare(self):
        """The disk of all second boots: KVM's first boot, with the apps installed."""
        self.disk("virgin")
        if self.boot("prepare", "kvm") is None:
            sys.exit("KVM's boot, which makes the disk, failed")
        time.sleep(60)
        for apk in ("playground-app-debug", "killprofile-fixture-debug"):
            adb("install", "-r", "-g", str(APKS / f"{apk}.apk"))
        shell("svc power stayon true; settings put system screen_off_timeout 1800000; settings put secure immersive_mode_confirmations confirmed")
        for file in ("load", "libfresh.so", "load.dex"):
            adb("push", str(BIN / file), f"/data/local/tmp/{file}")
        shell("chmod 755 /data/local/tmp/load")
        if self.part == "count":
            self.trying("kvm", "the code's compares", self.compares)
        # Each app once, so that what an app does only the first time is on the disk.
        for activity in (PLAYGROUND, SETTINGS):
            shell(f"am start -W -n {activity}")
            time.sleep(10)
        shell("input keyevent KEYCODE_HOME; sync")
        time.sleep(30)
        shell("sync; reboot -p", check=False)
        try:
            self.emu.wait(60)
        except subprocess.TimeoutExpired:
            pass
        self.stop("kvm")
        self.samples.clear(), self.notes.clear(), self.broken.clear()
        (OUT / "samples.tsv").unlink(missing_ok=True)
        (AVDS / "bench.avd").rename(AVDS / "bench.kept")

    def part_boot(self, arm, name):
        self.disk("virgin")
        took = self.boot(f"{name}-first", arm)
        if took is not None:
            self.add(arm, "first boot, s", took)
            self.add(arm, "first boot, host CPU seconds", cpu_seconds(self.emu.pid))
            if shown := self.until(rb"Displayed com\.android\.launcher3|Displayed .*[Ll]auncher", 120):
                self.add(arm, "first boot, to the launcher, s", shown)
        self.stop(arm)
        self.disk("kept")
        took = self.boot(f"{name}-second", arm)
        if took is None:
            return self.stop(arm)
        self.add(arm, "second boot, s", took)
        self.add(arm, "second boot, host CPU seconds", cpu_seconds(self.emu.pid))
        if shown := self.until(rb"Displayed com\.android\.launcher3|Displayed .*[Ll]auncher", 60):
            self.add(arm, "second boot, to the launcher, s", shown)
        for start, what in ((60, "host CPU 60 to 120 s after a boot, cores"), (240, "idle: host CPU 240 to 300 s after a boot, cores")):
            time.sleep(max(0, self.completed + start - time.monotonic()))
            self.add(arm, what, self.cores(60))
        pss, peak = memory(self.emu.pid)
        self.add(arm, "memory: proportional set of all processes, MB", pss)
        self.add(arm, "memory: sum of the peaks of the resident sets, MB", peak)
        self.about(arm)
        self.screen(arm, f"{name}-second")
        self.add(arm, "the host's own other guests took, s of CPU", steal() - self.steal_began)
        self.stop(arm)

    def part_intel(self, arm, name):
        """With 1 vCPU and then with 4, on the same host: `short` and the loads that run long. `run` looks at whose CPU the host has."""
        for self.cpus in 1, 4:
            self.about_row = f"{self.cpus} vCPU{'s' * (self.cpus > 1)}: "
            self.part_ab(arm, f"{name}-{self.cpus}", 3)
        self.about_row = ""

    part_amd = part_intel

    def runs_long(self, arm):
        data = Path(os.environ["RUNNER_TEMP"]) / "64m"
        if not data.exists():
            data.write_bytes(os.urandom(64 << 20))
        self.transfer(arm, "adb push, MiB/s", "push", str(data), "/data/local/tmp/64m")
        self.transfer(arm, "adb pull, MiB/s", "pull", "/data/local/tmp/64m", str(data) + ".back")
        # As much for every arm: what was compiled before has no part in it.
        self.trying(arm, "dex2oat", lambda: self.compile(arm, "dex2oat: the launcher to `speed`, s", "speed", "com.android.launcher3"))

    def part_one(self, arm, name):
        """`short` with one vCPU."""
        self.cpus = 1
        self.part_short(arm, name)

    def part_short(self, arm, name):
        """Both boots, memory, and what starts programs."""
        self.part_ab(arm, name, 3)

    def part_ab(self, arm, name, commands=None):
        """A short comparison of two of simee's own: both boots, and commands by adb with the host CPU that each takes."""
        for disk, what in (("virgin", "first boot"), ("kept", "second boot")):
            self.disk(disk)
            took = self.boot(f"{name}-{what[:5].strip()}", arm)
            if took is None:
                return self.stop(arm)
            self.add(arm, f"{what}, s", took)
            self.add(arm, f"{what}, host CPU seconds", cpu_seconds(self.emu.pid))
            if disk == "virgin":
                pss, peak = memory(self.emu.pid)
                self.add(arm, "memory at the end of the first boot: proportional set of all processes, MB", pss)
                self.add(arm, "memory at the end of the first boot: sum of the peaks of the resident sets, MB", peak)
                self.lived(arm, name)
                self.stop(arm)
        self.quiet(arm)
        self.add(arm, "idle for 20 s: host CPU, cores", self.cores(20))
        java = "CLASSPATH=/data/local/tmp/load.dex app_process {} /data/local/tmp Load 2 {}"
        for what, n, command in (
            ("true, 50 times in a shell", 4, "i=0; while [ $i -lt 50 ]; do /system/bin/true; i=$((i+1)); done"),
            ("echo", 40, "echo hi"),
            ("getprop", 40, "getprop"),
            ("pm list packages", 20, "pm list packages"),
            ("am start of Settings", 8, f"am start -W -n {SETTINGS}; am force-stop com.android.settings"),
            ("dumpsys activity", 10, "dumpsys activity > /dev/null"),
        )[:commands]:
            def run(what=what, n=n, command=command):
                shell(command)
                each, used = [], cpu_seconds(self.emu.pid)
                for _ in range(n):
                    began = time.perf_counter()
                    shell(command)
                    each.append((time.perf_counter() - began) * 1000)
                self.add(arm, f"{what}: ms", statistics.median(each))
                self.add(arm, f"{what}: host CPU, ms", (cpu_seconds(self.emu.pid) - used) * 1000 / n)

            self.trying(arm, what, run)
        if self.part in ("intel", "amd"):
            self.runs_long(arm)
        java_runs = (("ART's interpreter alone", "-Xusejit:false", 6), ("as it is", "", 1), ("as it is, 6 passes", "", 6))
        for what, flags, passes in () if commands else java_runs:
            def passes_of(what=what, flags=flags, passes=passes):
                first, last = [], []
                for _ in range(5):
                    each = [float(x) for x in re.findall(r"pass \d+\t([\d.]+)", shell(java.format(flags, passes)))]
                    first.append(each[0])
                    last.append(each[-1])
                self.add(arm, f"java arrays, {what}: first pass, ms", statistics.median(first))
                if passes > 1:
                    self.add(arm, f"java arrays, {what}: last pass, ms", statistics.median(last))

            self.trying(arm, f"java arrays, {what}", passes_of)
        pss, peak = memory(self.emu.pid)
        self.add(arm, "memory at the end: proportional set of all processes, MB", pss)
        self.add(arm, "memory at the end: sum of the peaks of the resident sets, MB", peak)
        self.lived(arm, name)
        self.add(arm, "the host's own other guests took, s of CPU", steal() - self.steal_began)
        self.stop(arm)

    def lived(self, arm, name):
        """Says which programs of the guest ended badly."""
        bad = r"F DEBUG *: .*?>>> .*? <<<|E AndroidRuntime: FATAL EXCEPTION.*|Kernel panic.*|Fatal signal.*"
        text = self.logcat.read_text(errors="replace") + self.log.read_text(errors="replace")
        for line in sorted(set(re.findall(bad, text)))[:20]:
            self.broken.append((self.round, arm, name, line[:200]))

    def used(self, arm, name, what):
        """A second boot that has settled, for `what`."""
        self.disk("kept")
        if self.boot(name, arm) is None:
            return self.stop(arm)
        self.quiet(arm)
        self.about(arm)
        self.screen(arm, name)
        what(arm)
        self.drift(arm)
        self.add(arm, "the host's own other guests took, s of CPU", steal() - self.steal_began)
        self.stop(arm)

    def starts(self, arm, name, activity, n):
        package = activity.split("/")[0]

        def start(what):
            began = time.monotonic()
            said = shell(f"am start -W -n {activity}")
            wall = (time.monotonic() - began) * 1000
            total = re.search(r"TotalTime: (\d+)", said)
            state = re.search(r"LaunchState: (\w+)", said)
            if not total:
                raise RuntimeError(f"no TotalTime: {said.strip()[-200:]}")
            return wall, int(total[1]), state[1] if state else "?"

        def cold():
            each = []
            for i in range(n + 1):
                shell(f"am force-stop {package}; input keyevent KEYCODE_HOME")
                time.sleep(3)
                each.append(start("cold"))
            self.add(arm, f"{name}, the boot's first start, ms", each[0][1])
            self.add(arm, f"{name}, cold start, ms", statistics.median(e[1] for e in each[1:]))
            self.note(arm, f"{name}: cold starts' LaunchState", " ".join(e[2] for e in each))

        def warm():
            each = []
            for i in range(n + 1):
                shell("input keyevent KEYCODE_HOME")
                time.sleep(2)
                each.append(start("warm"))
            self.add(arm, f"{name}, start from the background, ms", statistics.median(e[1] for e in each[1:]))
            self.add(arm, f"{name}, start from the background, `am start -W` by adb, ms", statistics.median(e[0] for e in each[1:]))

        self.trying(arm, f"{name}: cold start", cold)
        self.trying(arm, f"{name}: start from the background", warm)

    def swipes(self, arm, what, package):
        """Twenty swipes through emu's display socket on a fixed schedule of 1.3 s each: nothing starts in the guest for them."""

        def run():
            shell(f"dumpsys gfxinfo {package} reset")
            before, began = cpu_seconds(self.emu.pid), time.monotonic()
            for i in range(20):
                low, high = (1000, 400) if i % 2 == 0 else (400, 1000)
                self.api("swipe", x1=360, y1=low, x2=360, y2=high, duration_ms=300)
                time.sleep(max(0, began + 1.3 * (i + 1) - time.monotonic()))
            took, used = time.monotonic() - began, cpu_seconds(self.emu.pid) - before
            said = shell(f"dumpsys gfxinfo {package}")
            frames = int(re.search(r"Total frames rendered: (\d+)", said)[1])
            self.add(arm, f"{what}: frames a second", frames / took)
            if frames:
                for p in ("50", "90", "99"):
                    self.add(arm, f"{what}: frame time p{p}, ms", int(re.search(rf"{p}th percentile: (\d+)ms", said)[1]))
                self.add(arm, f"{what}: janky frames, %", float(re.search(r"Janky frames: \d+ \(([\d.]+)%", said)[1]))
            self.add(arm, f"{what}: host CPU, cores", used / took)

        self.trying(arm, what, run)

    def part_ui(self, arm, name):
        def use(arm):
            self.api = Api(str(BIN / "simee"))
            try:
                self.ui(arm, name)
            finally:
                self.api.close()

        self.used(arm, name, use)

    def ui(self, arm, name):
        api, png = self.api, str(OUT / "step.png")
        shell("input keyevent KEYCODE_HOME")
        time.sleep(3)
        self.times(arm, "API: tap, ms", 20, lambda: api("tap", x=360, y=600))
        self.times(arm, "API: screenshot to a file, ms", 20, lambda: api("screenshot", path=png))
        self.times(arm, "API: tap, then a screenshot, ms", 20, lambda: (api("tap", x=360, y=600), api("screenshot", path=png)))
        kept = {}
        began = time.monotonic()
        self.trying(arm, "observe", lambda: api("observe"))
        self.add(arm, "API: the first observe, which starts its reader, s", time.monotonic() - began)
        self.times(arm, "API: observe, ms", 15, lambda: kept.update(api("observe")))
        self.note(arm, "observe came from", str({k: kept.get(k) for k in ("source", "via", "backend_used", "fallback_reason") if k in kept})[:300])
        self.times(arm, "API: observe after a tap, ms", 10, lambda: (api("tap", x=360, y=600), api("observe")))
        self.times(arm, "API: observe with the stock tool, ms", 3, lambda: api("observe", backend="stock"))
        self.times(arm, "API: launch Settings, ms", 5, lambda: kept.update(api("launch", bundle_id="com.android.settings", wait_foreground=True)))
        self.note(arm, "launch came from", str({k: kept.get(k) for k in ("backend_used", "fallback_reason") if k in kept})[:300])
        shell("input keyevent KEYCODE_HOME")
        self.trying(arm, "tap to frame", lambda: self.latency(arm, name))
        self.starts(arm, "Settings", SETTINGS, 5)
        self.starts(arm, "the playground app (Compose)", PLAYGROUND, 4)
        shell("input keyevent KEYCODE_HOME")
        time.sleep(5)
        for run in ("first", "second"):
            self.swipes(arm, f"launcher swipes, {run} run", "com.android.launcher3")
            time.sleep(3)
        shell(f"am force-stop com.android.settings; am start -W -n {SETTINGS}")
        time.sleep(5)
        for run in ("first", "second"):
            self.swipes(arm, f"scrolling Settings, {run} run", "com.android.settings")
            time.sleep(3)
        self.trying(arm, "android-jank.sh", lambda: self.jank(arm))

    def jank(self, arm):
        """The swipes of docs/benchmarks.md, over adb."""
        said = subprocess.run(["scripts/android-jank.sh", SERIAL, str(self.emu.pid)], capture_output=True, text=True, timeout=600)
        if said.returncode:
            raise RuntimeError(said.stderr.strip()[-300:])
        got = dict(re.findall(r"(\w+)=(\S*)", said.stdout))
        for key, what in (("p50", "frame time p50, ms"), ("p90", "frame time p90, ms"), ("frames", "frames in 20 swipes"), ("janky_pct", "janky frames, %")):
            self.add(arm, f"android-jank.sh on the launcher: {what}", float(got[key]))

    def latency(self, arm, name):
        shell("settings put system pointer_location 1")
        time.sleep(5)
        cmd = [str(BIN / "input_latency"), "--socket", self.api.path, "--device", "bench", "--avd-dir", str(AVDS / "bench.avd")]
        cmd += ["--x", "500", "--y", "700", "--taps", "30", "--csv", str(OUT / f"{name}-latency.csv"), "--adb", ADB, "--serial", SERIAL]
        try:
            got = subprocess.run(cmd, capture_output=True, text=True, timeout=300)
            if got.returncode:
                raise RuntimeError(got.stderr.strip()[-300:])
            found = json.loads(got.stdout)
            for stage in found["stages"]:
                if stage["median_ms"] is not None:
                    self.add(arm, f"tap to frame: {stage['stage']}, median ms", stage["median_ms"])
                    if "changed frame" in stage["stage"]:
                        self.add(arm, f"tap to frame: {stage['stage']}, p90 ms", stage["p90_ms"])
            self.add(arm, "tap to frame: taps without a frame", found["missed"])
        finally:
            shell("settings put system pointer_location 0", check=False)

    def part_work(self, arm, name):
        self.used(arm, name, self.work)

    def transfer(self, arm, what, *args):
        def run():
            began = time.monotonic()
            adb(*args)
            return 64 / (time.monotonic() - began)

        self.trying(arm, what, lambda: self.add(arm, what, statistics.median(run() for _ in range(3))))

    def lines(self, arm, what, command, unit):
        def run():
            began = time.monotonic()
            said = shell(command)
            took = (time.monotonic() - began) * 1000
            for line in said.splitlines():
                key, tab, value = line.partition("\t")
                if tab and key == "clock":
                    self.note(arm, "the load's clock against the host's", f"{float(value) / took:.2f}")
                elif tab:
                    self.add(arm, f"{key}, ms" if key.startswith("java") else f"{key}{unit}", float(value))

        self.trying(arm, what, run)

    def work(self, arm):
        self.times(arm, "adb shell echo, ms", 10, lambda: shell("echo hi"))
        self.times(arm, "adb shell getprop, ms", 10, lambda: shell("getprop ro.build.version.sdk"))
        self.times(arm, "adb shell pm list packages, ms", 5, lambda: shell("pm list packages"))
        self.times(arm, "adb shell am start, ms", 5, lambda: shell(f"am start -n {SETTINGS}"))
        self.times(arm, "adb shell dumpsys activity, ms", 3, lambda: shell("dumpsys activity activities"))
        shell("input keyevent KEYCODE_HOME")
        data = Path(os.environ["RUNNER_TEMP"]) / "64m"
        if not data.exists():
            data.write_bytes(os.urandom(64 << 20))
        self.transfer(arm, "adb push, MiB/s", "push", str(data), "/data/local/tmp/64m")
        self.transfer(arm, "adb pull, MiB/s", "pull", "/data/local/tmp/64m", str(data) + ".back")

        def same():
            if data.read_bytes() != Path(str(data) + ".back").read_bytes():
                raise RuntimeError("what came back differs from what was sent")

        self.trying(arm, "adb push and pull", same)
        self.times(arm, "a shell loop of 100,000, ms", 3, lambda: shell("i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done"))
        md5 = "for j in 1 2 3 4; do (dd if=/dev/zero bs=1048576 count=64 2>/dev/null | md5sum >/dev/null) & done; wait"
        self.times(arm, "4 md5 of 64 MiB at once, ms", 3, lambda: shell(md5))
        self.lines(arm, "the C load", "/data/local/tmp/load", ", ns")
        for _ in range(3):
            self.lines(arm, "new code", "/data/local/tmp/load fresh /data/local/tmp/libfresh.so", "")
        self.lines(arm, "the Java load", "CLASSPATH=/data/local/tmp/load.dex app_process /data/local/tmp Load", "")

        def install(what, apk, n):
            each = []
            for _ in range(n):
                began = time.monotonic()
                adb("install", "-r", "-g", str(APKS / f"{apk}.apk"))
                each.append(time.monotonic() - began)
            self.add(arm, what, statistics.median(each))

        self.trying(arm, "install", lambda: install("adb install of a 4 MB app, s", "killprofile-fixture-debug", 3))
        self.trying(arm, "install", lambda: install("adb install of a 39 MB app, s", "playground-app-debug", 2))

        self.trying(arm, "dex2oat", lambda: self.compile(arm, "dex2oat: an app with 11 MB of dex (debuggable, so ART only verifies it), s", "speed", FIXTURE))
        self.trying(arm, "dex2oat", lambda: self.compile(arm, "dex2oat: the launcher to `speed`, s", "speed", "com.android.launcher3"))

    def compile(self, arm, what, mode, package):
        began = time.monotonic()
        said = shell(f"cmd package compile -v -m {mode} -f {package}", timeout=900)
        took = time.monotonic() - began
        self.add(arm, what, took)
        # What dex2oat itself says of each file it compiled.
        say(f"{arm} {package}: {' '.join(said.split())[:900]}")
        if "Final Status: PERFORMED" not in said:
            raise RuntimeError(said.strip()[-200:])

    # Where the time goes.

    def window(self, arm, name, what, step):
        """`step` under `perf`: host CPU seconds by thread and by symbol. The clock of `perf` counts a thread only while it runs."""
        perf = self.record()
        time.sleep(1)
        before, began = cpu_seconds(self.emu.pid), time.monotonic()
        self.trying(arm, what, step)
        self.recorded(perf, arm, name, what, time.monotonic() - began, cpu_seconds(self.emu.pid) - before)

    def has_vcpu(self):
        names = [n for pid in children(self.emu.pid) for n in Path(f"/proc/{pid}/task").glob("*/comm")]
        return any(n.exists() and n.read_text().startswith("vcpu") for n in names)

    def record(self):
        pids = ",".join(map(str, children(self.emu.pid)))
        perf = ["perf", "record", "-q", "-F", str(HERTZ), "-e", "cpu-clock", "-o", str(OUT / "perf.data"), "-p", pids]
        return subprocess.Popen(perf, stderr=subprocess.DEVNULL)

    def recorded(self, perf, arm, name, what, took, used):
        data = OUT / "perf.data"
        perf.send_signal(signal.SIGINT)
        perf.wait(120)
        report = ["perf", "report", "-i", str(data), "-F", "sample,comm,dso,sym", "-t", "~", "--stdio"]
        text = subprocess.run(report, capture_output=True, text=True, errors="replace").stdout
        data.unlink(missing_ok=True)
        file = re.sub(r"[^a-z0-9]+", "-", f"{name}-{what}".lower())
        (OUT / f"{file}.profile").write_text(text)
        threads, symbols = {}, {}
        for line in text.splitlines():
            parts = [p.strip() for p in line.split("~", 3)]
            if line.startswith("#") or len(parts) != 4 or not parts[0].isdigit():
                continue
            n, comm, dso, symbol = int(parts[0]), *parts[1:]
            vcpu = comm.startswith(("vcpu", "CPU "))
            symbol = "translated guest code" if "simee-code" in dso or (dso.startswith("[JIT]") and vcpu) else symbol
            thread = "vCPUs" if vcpu else re.sub(r"\d+", "#", comm)
            threads[thread] = threads.get(thread, 0) + n
            if vcpu:
                symbols[dso, symbol] = symbols.get((dso, symbol), 0) + n
        lines = [f"### {arm}: {what}: {took:.1f} s, {used:.1f} s of host CPU", ""]
        if not threads.get("vCPUs"):
            raise RuntimeError(f"{arm} {what}: perf saw no vCPU")
        lines += ["  ".join(f"{t} {n / HERTZ:.2f}" for t, n in sorted(threads.items(), key=lambda x: -x[1])[:12]), ""]
        lines += [f"{n / HERTZ:7.2f} s  {dso[:24]:24}  {symbol[:120]}" for (dso, symbol), n in sorted(symbols.items(), key=lambda x: -x[1])[:35]]
        with (OUT / "profiles.md").open("a") as to:
            to.write("\n".join(lines) + "\n\n")
        print("\n=== PROFILE", *lines, "=== END", sep="\n", flush=True)

    def part_epyc1(self, arm, name):
        """Both boots with 1 vCPU, all of each under `perf`: on an EPYC 9V74 alone, or as `amd1` on any AMD host."""
        self.cpus = 1
        for disk in "virgin", "kept":
            self.disk(disk)
            began = {}
            self.started = lambda began=began: began.update(perf=self.record())
            took = self.boot(f"{name}-{disk}", arm)
            self.started = None
            if took is None:
                return self.stop(arm)
            used = cpu_seconds(self.emu.pid)
            self.add(arm, f"{disk} boot, s", took)
            self.add(arm, f"{disk} boot, host CPU seconds", used)
            self.recorded(began["perf"], arm, name, f"{disk} boot", took, used)
            if disk == "virgin":
                self.lived(arm, name)
            self.stop(arm)

    part_amd1 = part_epyc1

    each = {}

    def compared(self):
        """All boots together, by the rule of 2026-12-26: a median at most 5% under the first arm's, and of those under 70% of that one's median
        at most 5 points more."""
        for what in "push", "pull":
            first = self.each.get((what, self.arms[0]))
            for arm in self.arms if first else ():
                if x := self.each.get((what, arm)):
                    limit = 0.7 * statistics.median(first)
                    low = 100 * sum(v < limit for v in x) / len(x)
                    say(f"COMPARED {what} {arm}: {len(x)}, median {statistics.median(x):.1f} MiB/s, {statistics.median(x) / statistics.median(first):.3f} of "
                        f"the first arm's; {low:.1f}% under {limit:.0f}")

    def part_pulls(self, arm, name):
        """Transfers with 1 vCPU, 40 of each in one second boot: `ab` has three, which can all be slow ones."""
        self.cpus = 1

        def use(arm):
            data = Path(os.environ["RUNNER_TEMP"]) / "64m"
            if not data.exists():
                data.write_bytes(os.urandom(64 << 20))
            for what, args in ("push", (str(data), "/data/local/tmp/64m")), ("pull", ("/data/local/tmp/64m", str(data) + ".back")):
                each = []
                for _ in range(40):
                    began = time.monotonic()
                    adb(what, *args)
                    each.append(64 / (time.monotonic() - began))
                say(f"{arm} {self.round} {what}: {' '.join(str(round(x)) for x in each)}")
                self.add(arm, f"adb {what}, MiB/s, median of 40 in a boot", statistics.median(each))
                self.each.setdefault((what, arm), []).extend(each)
            self.compared()

        self.used(arm, name, use)

    def part_profile(self, arm, name):
        def use(arm):
            self.api = Api(str(BIN / "simee"))
            try:
                for what in self.set["windows"].split():
                    step = getattr(self, f"window_{what}")
                    # `load` has a window for each of its loads.
                    if what == "load":
                        step(arm)
                    else:
                        self.window(arm, name, what, lambda step=step: step(arm))
                    time.sleep(5)
            finally:
                self.api.close()

        self.used(arm, name, use)

    def part_count(self, arm, name):
        """What emu counts in a boot that also does one thing of `windows` five times. `nothing` is that boot alone."""
        for what in self.set["windows"].split():
            self.api = Api(str(BIN / "simee"))
            step = getattr(self, f"window_{what}", lambda arm: None)

            def use(arm, what=what, step=step):
                began, used = time.monotonic(), cpu_seconds(self.emu.pid)
                for _ in range(5):
                    self.trying(arm, what, lambda: step(arm))
                say(f"{arm} {what}: {time.monotonic() - began:.1f} s, {cpu_seconds(self.emu.pid) - used:.1f} s of host CPU")

            try:
                self.used(arm, f"{name}-{what}", use)
            finally:
                self.api.close()
            lines = self.log.read_text(errors="replace").splitlines()
            print(f"\n=== COUNT {arm} {what}", *[x for x in lines if x.startswith("count: vcpu")], "=== END", sep="\n", flush=True)

    def part_count1(self, arm, name):
        """`count` with one vCPU."""
        self.cpus = 1
        self.part_count(arm, name)

    def window_launcher2oat(self, arm):
        """dex2oat of the launcher to `speed`, which is 11 to 14 s of the same program."""
        shell("cmd package compile -m speed -f com.android.launcher3", timeout=900)

    def window_idle(self, arm):
        time.sleep(max(60, self.completed + 300 - time.monotonic()))

    def window_launcher(self, arm):
        shell("input keyevent KEYCODE_HOME")
        self.swipes(arm, "launcher swipes under perf", "com.android.launcher3")

    def window_settings(self, arm):
        for _ in range(6):
            shell("am force-stop com.android.settings; input keyevent KEYCODE_HOME")
            time.sleep(1)
            shell(f"am start -W -n {SETTINGS}")

    def window_playground(self, arm):
        for _ in range(4):
            shell(f"am force-stop {PLAYGROUND.split('/')[0]}; input keyevent KEYCODE_HOME")
            time.sleep(1)
            shell(f"am start -W -n {PLAYGROUND}")

    def window_observe(self, arm):
        shell("input keyevent KEYCODE_HOME")
        for _ in range(40):
            self.api("observe")

    def window_dex2oat(self, arm):
        shell(f"cmd package compile -m speed -f {FIXTURE}")

    def window_install(self, arm):
        adb("install", "-r", "-g", str(APKS / "playground-app-debug.apk"))

    def window_java(self, arm):
        shell("CLASSPATH=/data/local/tmp/load.dex app_process /data/local/tmp Load")

    def window_fresh(self, arm):
        for _ in range(10):
            shell("/data/local/tmp/load fresh /data/local/tmp/libfresh.so")

    def window_echo(self, arm):
        for _ in range(100):
            shell("echo hi")

    def window_getprop(self, arm):
        for _ in range(100):
            shell("getprop")

    def window_true(self, arm):
        """A program that does nothing, started by a shell that is there already."""
        shell("i=0; while [ $i -lt 200 ]; do /system/bin/true; i=$((i+1)); done")

    def window_compares(self, arm):
        """Which of the image's compiled code has repeated comparisons, by their bytes, and what is before a `repe cmpsq`."""
        found = shell("find /apex/com.android.art /system/framework /system/lib64 /apex/com.android.runtime /system_ext /system/priv-app "
                      "-type f \\( -name '*.oat' -o -name '*.odex' -o -name 'libart.so' -o -name 'libc.so' -o -name 'libhwui.so' \\) 2>/dev/null; true")
        kinds = {"cmpsq": b"\xf3\x48\xa7", "cmpsw": b"\x66\xf3\xa7", "cmpsw'": b"\xf3\x66\xa7", "cmpsd": b"\xf3\xa7", "cmpsb": b"\xf3\xa6", "jecxz": b"\x67\xe3"}
        kept = Path(os.environ["RUNNER_TEMP"]) / "code"
        for path in found.split():
            if "/x86/" in path or subprocess.run([ADB, "-s", SERIAL, "pull", path, str(kept)], capture_output=True).returncode:
                continue
            data = kept.read_bytes()
            counts = {k: data.count(v) for k, v in kinds.items()}
            if any(counts.values()):
                say(f"compares in {path} ({len(data)} bytes): {counts}")
            at, shown = data.find(kinds["cmpsq"]), 0
            while at >= 0 and shown < 2:
                say(f"  at {at:#x}: {data[max(0, at - 40):at + 12].hex(' ')}")
                at, shown = data.find(kinds["cmpsq"], at + 1), shown + 1

    def window_push(self, arm):
        data = Path(os.environ["RUNNER_TEMP"]) / "64m"
        data.write_bytes(os.urandom(64 << 20))
        for _ in range(4):
            adb("push", str(data), "/data/local/tmp/64m")

    def window_load(self, arm):
        """Each load that `loads` names, one after another, in a window of its own."""
        for name in self.set["loads"].split(","):
            if name.strip():
                self.window(arm, f"load-{self.round}", name.strip(), lambda name=name: self.lines(arm, "load", f"/data/local/tmp/load '{name.strip()}'", ", ns"))

    def run(self):
        if (vendor := {"intel": "GenuineIntel", "amd": "AuthenticAMD", "epyc1": "EPYC 9V74", "amd1": "AuthenticAMD", "pulls": "AuthenticAMD"}.get(self.part)) and vendor not in Path("/proc/cpuinfo").read_text():
            sys.exit(f"this host has {cpu_model()}: run the job again for another one")
        self.prepare()
        for self.round in range(1, self.rounds + 1):
            for arm in self.arms if self.round % 2 else reversed(self.arms):
                getattr(self, f"part_{self.part}")(arm, f"{self.part}-{arm}-{self.round}")
            self.table()
        if self.part in ("intel", "amd") and self.set["windows"]:
            # Which blocks ran, for those that count; no figure of time comes from these boots.
            counting = [a for a in self.set["loads"].split(",") if a]
            for arm in counting:
                for self.cpus in 1, 4:
                    self.part_count(arm, f"count-{arm}-{self.cpus}")


def cpu_model():
    said = subprocess.run(["lscpu"], capture_output=True, text=True).stdout
    return (re.search(r"Model name:\s*(.*)", said) or ["", "an unnamed CPU"])[1]


if __name__ == "__main__":
    Use(sys.argv[1]).run()
