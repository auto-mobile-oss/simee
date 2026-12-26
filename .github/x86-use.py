#!/usr/bin/env python3
"""How simee's own x86-64 CPU compares in use with the patched QEMU, on a Linux host without KVM: `x86-use.py <part>`.
`.github/x86-use/hive.sh` makes everything it needs and starts it.

Boots every arm in turn, the first one another in each round, and does in each boot what the part says; one table after each
round. `x86-use.py table <part>` makes the table and the records again from what is there.

Fixed on 2026-12-26, before the first run under the quiet gate:

- The rows that count are those of `COUNT`. Every other row is there to explain them, and nothing is claimed from it alone.
- An arm is faster or slower in a row than the one it is compared with (`AGAINST`) only if both have a number from every one of
  at least 3 rounds, neither one's spread (IQR over median) is over the row's noise budget (scripts/bench/noise-budgets.tsv),
  their medians are at least 5 % apart, and no round of one lies among the other's. Else the row is `level or not shown`, or
  `too noisy`. With 3 rounds, two arms that are the same lie apart by chance in 1 row of 10.
- A boot during which the host's memory changed (Hive adds some while a machine runs), or that left less than 1 GB of it available, makes the row
  unfit to publish too. So does a boot on a host with another amount of memory than the part's first boot had, since 2026-12-26. boots.tsv has both for each boot. Without its file in cells/ a round's arm runs again at the next start.
- A boot in which the host's own other guests took more than 1 % of its CPU time (steal) makes the row unfit to publish.
- `boot`, `ui`, `work`, `stock` and `unpatched`, and `transfers` since, repeat for steal; written on 2026-12-26 before any run used it. One arm in one round is a cell. A cell
  with any boot over that 1 % is thrown away whole and run again, after a pause of 10 minutes, then 20, then 30 each time. Nothing but the
  steal decides that: no result is looked at. A cell gets at most 6 tries, those before a restart included. After the sixth the part ends as "host too noisy", and none of
  its rows is claimed or published. Every cell thrown away stays in thrown/ with its results and its steal, and table.md says how many each arm lost.
  What was measured before this rule had none: `boot`, `ui`, `work` and `pulls` at 1e3f31597. Those cells are in out/, and these parts now use out-steal/. `pulls` and
  `check` still don't repeat.
- The number of rounds (ROUNDS, 3 or more) and the arms are fixed by a part's first start: another start with others is refused. Before the last round no row has
  a verdict or may be published. With 5 rounds, two arms that are the same lie apart by chance in 1 row of 126.
- Does steal come with the arm? In the 27 boots of `boot` and `work` at 1e3f31597 no such thing shows: 5 of 9 boots of `qemu` were over 1 %, 6 of 9 of `soft`
  and 5 of 9 of `soft-copies`, and steal hardly goes with a boot's length (rank correlation 0.07 in `boot`, 0.20 in `work`). In `boot` it comes in
  spells: a boot is like the one before it (0.65), which is why the pauses are long. That is too few boots to rule out a small effect. An arm that keeps more CPUs
  busy can lose more to steal, and would then be thrown away more often; the count for each arm is there to show it.
- Steal counts over the whole boot, its idle minutes too. boots.tsv also has that of the time until Android had booted; no rule uses it.
- GitHub's runners, written on 2026-12-26 before the first run there: `boot`, `ui` and `work` with ARMS="qemu soft" and ROUNDS=5 also run on them
  (.github/workflows/x86-use-github.yml), all arms of a part in one job on one runner. The rows, the budgets, the quiet gate and its limit, the
  steal rule and the verdicts are the ones above. 5 rounds is fixed: a cell of `boot` took up to 10 minutes on those hosts without the gate,
  one of `ui` 8 and one of `work` 4.4, so 10 cells and what comes before them fit a job's 6 hours two times over. /dev/kvm is there, and its rights are
  taken away before each boot of either arm. A job can't go on later: what isn't finished when X86_USE_ENDS comes (seconds since 1970) ends the part
  without a verdict, as do a pause and a further try that wouldn't be done by then. A part that ended so, or as "host too noisy", or that failed before
  its last round may start again from nothing, on another runner. The first run of a part that has all its rounds is the one that counts.
- Hive and GitHub are never mixed: no row, median or verdict has rounds of both, and neither is run again because of what the other says. If both
  finish, both are published, also where they disagree: Hive's in docs/benchmarks.md's section on Linux VMs, GitHub's in its section "GitHub runner"
  with the CPU's name and a link to the run (#453). Where a complete run has rows that can't be published, it is said which and why.
- `pulls`: copies pass if the median of all pulls, and that of all pushes, is at most 5 % below the first arm's, and the share
  of transfers under 70 % of the first arm's median is at most 5 percentage points above the first arm's.
- `transfers`, written on 2026-12-26 before its first run: `pulls` again with builds that differ by the copies alone, main 4e7f11803 as `soft-main` and
  8e9917b36 as `soft-copies`, 8 rounds, and with `soft-again`, which is 4e7f11803 built a second time. The run of `pulls` at 1e3f31597 is void: its first
  arm had later changes of main too. The rule and its limits are those of `pulls`, for the pulls and the pushes of all 8 rounds, and there is no answer
  before the last. If `soft-again` passes, the answer is that of `soft-copies`. If it fails, equal builds fail by this rule, and the answer
  is "not decided" whatever `soft-copies` did: that takes more transfers, not a softer limit. Shown beside it, and deciding nothing: how often
  the rule fails when the 16 boots of the two equal builds are divided 8 and 8 in every way.
  It repeats for steal as `boot` does. Of the 40 pushes and the 40 pulls each it has the CPU time of the vCPU's thread and of the other ones, and how
  long the vCPU's waited for a CPU. After the answer, 12 boots that count for nothing above say what emu counts in the pulls alone: these builds print
  their counters only when they end, so each arm has two boots with 200 pulls and two that idle for as long instead.
- `stock`: the SDK emulator's own `-accel off` beside `qemu` and `soft`. For every arm alike a boot is over when `getprop sys.boot_completed` answers
  1 over adb, asked every 2 s, and the second boot is of the disk that the arm's own first boot of the round left. A boot that takes longer than
  3600 s, or whose emulator ends by itself, is a result of its own. One over the limit counts as 3600 s, in favor of the slower arm. Where the
  worst round of one arm is at most half of the best round of the other, it is better or worse whatever the spread; whether the figure may be
  published is still for the noise budget to say.
- `unpatched`: QEMU 11.1.3 as its release is against the same with simee's patches, both built on this host by scripts/qemu-build.sh with the same flags.
- `check`: first boots with EMU_X86_CHECK=3, the depth of the soak's checked arm. The change passes if it is better, as above, in the
  time of the boot, and it doesn't check less: the median of the runs compared for each block made is at least 95 % of the first arm's, the
  share of runs compared only in part is at most 1 percentage point above the first arm's, and no boot of either arm found a mismatch.
  The runs compared in all are shown beside it. A longer boot does more by the clock, so they may be fewer in a shorter one: under 90 % of the
  first arm's the answer says so.
"""

import importlib.util
import itertools
import json
import os
import re
import shutil
import signal
import socket
import statistics
import subprocess
import sys
import threading
import time
from pathlib import Path

HOME = Path(os.environ["ANDROID_HOME"])
ADB = str(HOME / "platform-tools/adb")
AVDS = Path(os.environ["ANDROID_AVD_HOME"])
SERIAL = "emulator-5554"
WORK = Path(os.environ.get("USE_DIR", ".")).resolve()
# These run a cell again that lost too much to the host's other guests, by the rule at the top.
REPEATING = sys.argv[-1] in ("boot", "ui", "work", "stock", "unpatched", "transfers")
OUT = WORK / ("out-steal" if REPEATING else "out") / sys.argv[-1]
BIN = WORK / "bins"
APKS = WORK / "apks"
SUMMARIZE = "scripts/bench/summarize.py"
TICK = os.sysconf("SC_CLK_TCK")
PLAYGROUND = "dev.jasonpearson.automobile.playground/.MainActivity"
SETTINGS = "com.android.settings/.Settings"
FIXTURE = "dev.jasonpearson.automobile.killprofilefixture"
# Seconds a boot may take.
BOOT_LIMIT = {"check": 4 * 3600, "stock": 3600, "unpatched": 3600}.get(sys.argv[-1], 900)
HERTZ = 499
# How each arm is started, whether it may open /dev/kvm, and the line in which emu says what runs the guest's CPU.
ARMS = {
    "qemu": ({"EMU_X86_BOARD": "qemu"}, ["-accel", "off"], False, r"guest CPU on TCG"),
    # As a user without KVM gets it: nothing is set.
    "soft": ({}, [], False, r"guest CPU i[ns] simee's own x86-64 CPU"),
    "kvm": ({"EMU_X86_BOARD": "native"}, [], True, r"guest CPU on KVM"),
    # The SDK's own emulator, as Google ships it. It says nothing of its CPU: that it was told `-accel off` and holds no /dev/kvm has to do.
    "stock": ({"ANDROID_I_WANT_MY_TCG": "yes"}, ["-accel", "off"], False, r""),
    # QEMU, its CPU without what simee's own doesn't offer the guest.
    "qemu-plain": ({"EMU_X86_BOARD": "qemu"}, ["-accel", "off"], False, r"guest CPU on TCG"),
    # Counts why blocks were left and what was interpreted, and is slower for it.
    "soft-count": ({"EMU_X86_BOARD": "soft", "EMU_X86_COUNT": "1"}, [], False, r"guest CPU i[ns] simee's own x86-64 CPU"),
}
# What each arm is compared with, and the rows that count: see the top.
AGAINST = {"soft": "qemu", "soft-copies": "soft", "soft-links": "soft-base", "qemu-built": "qemu-unpatched"}
if sys.argv[-1] == "transfers":
    AGAINST = {"soft-copies": "soft-main", "soft-again": "soft-main"}
if sys.argv[-1] == "stock":
    AGAINST = {"soft": "stock", "qemu": "stock"}
# An SDK of the stock emulator's own, so that nothing else finds its libraries there.
STOCK = WORK / "stock-sdk"
MOST_STEAL = 1.0
TRIES = 6
# Minutes after each try that was thrown away.
PAUSES = (10, 20, 30, 30, 30)
LEAST_MB = 1024
COUNT = {
    "unpatched": """first boot, s
second boot, s
second boot, host CPU seconds
host CPU 60 to 120 s after a boot, cores
idle: host CPU 240 to 300 s after a boot, cores
launcher swipes, second run: frames a second
launcher swipes, second run: frame time p50, ms
launcher swipes, second run: frame time p90, ms
launcher swipes, second run: janky frames, %
launcher swipes, second run: host CPU, cores""",
    "stock": """first boot, s
second boot, s
second boot, host CPU seconds
host CPU 60 to 120 s after a boot, cores
idle: host CPU 240 to 300 s after a boot, cores
memory: proportional set of all processes, MB""",
    "check": """first boot, s
first boot, host CPU seconds""",
    "boot": """first boot, s
first boot, host CPU seconds
second boot, s
second boot, host CPU seconds
host CPU 60 to 120 s after a boot, cores
idle: host CPU 240 to 300 s after a boot, cores
memory: proportional set of all processes, MB""",
    "ui": """launcher swipes, second run: frames a second
launcher swipes, second run: frame time p50, ms
launcher swipes, second run: frame time p90, ms
launcher swipes, second run: janky frames, %
launcher swipes, second run: host CPU, cores
scrolling Settings, second run: frames a second
scrolling Settings, second run: frame time p50, ms
scrolling Settings, second run: janky frames, %
Settings, cold start, ms
the playground app (Compose), cold start, ms
the playground app (Compose), start from the background, ms
tap to frame: tap -> first changed frame seen, median ms
API: tap, then a screenshot, ms
API: observe, ms""",
    "work": """adb shell echo, ms
adb shell pm list packages, ms
adb push, MiB/s
adb pull, MiB/s
adb install of a 39 MB app, s
dex2oat: the launcher to `speed`, s
a shell loop of 100,000, ms
4 md5 of 64 MiB at once, ms
integer: a bytecode interpreter's step, ns
integer: a SHA-256 round in C, ns
floating point: SSE matrix product, a multiply-add, ns
floating point: libm's sin, exp and pow, ns
memory: a random load in 64 MiB, ns
kernel: a system call, ns
kernel: a page fault, new page, ns
kernel: fork and exec of true, ns
new code: first run, a function, ns
java: arithmetic on arrays, first pass, ms
java: arithmetic on arrays, later passes, ms
java: hash maps and strings, later passes, ms""",
    "pulls": """adb push, MiB/s, median of 40 in a boot
adb pull, MiB/s, median of 40 in a boot""",
}
COUNT["transfers"] = COUNT["pulls"]
MORE_IS_BETTER = ("MiB/s", "frames a second")
HIDDEN = "avx avx2 fma f16c bmi1 bmi2 movbe abm rdrand rdseed adx vaes pclmulqdq sse4a xsave xsaveopt".split()


def built_qemu(arm):
    """The QEMU that hive.sh built for this arm, or None."""
    at = BIN / f"{arm}.path"
    return at.read_text().strip() if at.exists() else None


def arm_of(arm):
    """How `arm` is started, and its emu. `soft-NAME` is the emu that the setting `emus` built from another branch,
    and `soft-NAME+N` the same with `EMU_X86_SHARED=N`. With `soft-count...` it counts."""
    if qemu := built_qemu(arm):
        return {**ARMS["qemu"][0], "EMU_QEMU": qemu}, *ARMS["qemu"][1:], BIN / "emu"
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


def renderer(logcat):
    """What draws the screen, and on which driver. SurfaceFlinger's dump has a line `GLES:` only where it draws with GL, and API 36 draws with Vulkan."""
    found = [m[1] for m in (re.search(r"RenderEngine with (Skia\w+ Backend(?: \(\w+\))?)", logcat), re.search(r"ANGLE +: .*Renderer \((.*)\)", logcat)) if m]
    props = [f"{p}={v}" for p in ("debug.renderengine.backend", "ro.hardware.egl", "ro.hardware.vulkan") if (v := shell(f"getprop {p}").strip())]
    return "; ".join([*found, *props])[:300] or "neither the log nor the properties say"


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


def threads(pid):
    """Seconds so far of the threads of a process and all below it: the vCPUs' in user and in system mode and their wait for a CPU, and
    all other threads' CPU time."""
    vcpu_user = vcpu_system = waited = others = 0.0
    for at in children(pid):
        for task in Path(f"/proc/{at}/task").glob("[0-9]*"):
            try:
                name, _, rest = (task / "stat").read_text().partition("(")[2].rpartition(")")
                user, system = (int(x) / TICK for x in rest.split()[11:13])
                if not name.startswith("vcpu"):
                    others += user + system
                    continue
                vcpu_user, vcpu_system = vcpu_user + user, vcpu_system + system
                waited += int((task / "schedstat").read_text().split()[1]) / 1e9
            except (OSError, IndexError):
                pass
    return {"the vCPU's thread, user": vcpu_user, "the vCPU's thread, system": vcpu_system, "all other threads": others, "the vCPU's thread waited for a CPU": waited}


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


def bench():
    """scripts/bench/summarize.py, for its budgets and its spread."""
    spec = importlib.util.spec_from_file_location("summarize", SUMMARIZE)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def host_now():
    return json.loads(subprocess.run([sys.executable, "-I", SUMMARIZE, "host"], check=True, capture_output=True, text=True).stdout)


def leftovers():
    """Stops what a run that was killed left behind: only the processes it wrote down, and only if they still run its device."""
    kept = WORK / "emu.pids"
    for pid in kept.read_text().split() if kept.exists() else ():
        try:
            said = Path(f"/proc/{pid}/cmdline").read_bytes().split(b"\0")
        except OSError:
            continue
        if re.fullmatch(rb"emu.*|qemu-.*|simee", Path(said[0].decode()).name.encode()) and (b"bench" in b" ".join(said) or b"serve" in said):
            say(f"stopping {pid}, which an earlier run left: {b' '.join(said)[:120].decode(errors='replace')}")
            try:
                os.kill(int(pid), signal.SIGINT)
                time.sleep(10)
                os.kill(int(pid), signal.SIGKILL)
            except ProcessLookupError:
                pass
    kept.unlink(missing_ok=True)


def host_memory():
    """MB the host has, and MB that are available."""
    found = dict(re.findall(r"(?m)^(MemTotal|MemAvailable): +(\d+)", Path("/proc/meminfo").read_text()))
    return int(found["MemTotal"]) // 1024, int(found["MemAvailable"]) // 1024


def stalled():
    """Seconds in which some process waited for memory, or None if this kernel doesn't count them."""
    try:
        return int(re.search(r"some .*total=(\d+)", Path("/proc/pressure/memory").read_text())[1]) / 1e6
    except (OSError, TypeError):
        return None


class Memory(threading.Thread):
    """Looks at the host's memory every 5 s while a boot runs."""

    def __init__(self):
        super().__init__(daemon=True)
        self.ended, self.began = threading.Event(), stalled()
        self.seen = [host_memory()]
        self.start()

    def run(self):
        while not self.ended.wait(5):
            self.seen.append(host_memory())

    def end(self):
        self.ended.set()
        self.join()
        self.seen.append(host_memory())
        total, available = zip(*self.seen)
        waited = None if self.began is None else round(stalled() - self.began, 2)
        return {"host_mb_first": total[0], "host_mb_last": total[-1], "changes": sum(a != b for a, b in zip(total, total[1:])),
                "least_available_mb": min(available), "stalled_for_memory_s": waited}


def grow(goal=15000):
    """Has a host that adds memory only when little is left add it now, before anything is measured: takes some, always leaving 1.2 GB."""
    kept, since = [], time.monotonic()
    before = total = host_memory()[0]
    while total < goal:
        now, available = host_memory()
        if now > total:
            total, since = now, time.monotonic()
        if available > 1200 + 256:
            kept.append(bytearray(b"\1") * (256 << 20))
        elif time.monotonic() - since > 60:
            break
        else:
            time.sleep(1)
    kept.clear()
    say(f"the host has {total} MB, and had {before} before it was asked for more")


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
        with (WORK / "emu.pids").open("a") as to:
            to.write(f"{self.serve.pid}\n")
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
        self.samples, self.notes, self.broken, self.boots = [], {}, [], []
        self.round = 0
        self.gated = self.set.get("gate") == "yes"
        # EMU_X86_CHECK of the boots that count.
        self.checked = ""
        # What makes the disk of all second boots.
        self.maker = self.set.get("prepare", "kvm")
        # Seconds the longest try took, its waits for a quiet host included; before the first, more than any should.
        self.longest = 20 * 60.0
        # Before each row's name.
        self.about_row = ""
        OUT.mkdir(parents=True, exist_ok=True)

    def fix(self, start):
        """The arms and the number of rounds are those of the first start."""
        file, now = OUT / "fixed.json", {"arms": self.arms, "rounds": self.rounds}
        if not file.exists():
            if start:
                file.write_text(json.dumps(now))
            return
        fixed = json.loads(file.read_text())
        if start and fixed != now:
            sys.exit(f"{self.part} was started here with {fixed}, and this is {now}: go on with those, or keep {OUT} elsewhere and begin anew")
        self.arms, self.rounds = fixed["arms"], fixed["rounds"]

    # Cells that were thrown away.

    def thrown(self, cell=None):
        """What is in thrown/, of one cell or of all."""
        found = sorted((OUT / "thrown").glob(f"{cell or '*'}-try*.json"))
        return [json.loads(f.read_text()) for f in found]

    def too_noisy(self):
        """The cells that had all their tries, and no result."""
        each = {}
        for t in self.thrown():
            each[t["cell"]] = each.get(t["cell"], 0) + 1
        return [c for c, n in each.items() if n >= TRIES and not (OUT / "cells" / f"{c}.json").exists()]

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

    def rounds_of(self, arm, what):
        """One number a round: the median of those a round has. A boot over the limit has the limit."""
        each = {}
        for r, a, w, v in self.samples:
            if isinstance(v, str):
                if not v.startswith("over "):
                    continue
                v = float(v.removeprefix("over "))
            if a == arm and w == what:
                each.setdefault(r, []).append(v)
        return [statistics.median(v) for _, v in sorted(each.items())]

    def verdict(self, arm, what, ours, theirs):
        """By the rule at the top."""
        if self.too_noisy():
            return "host too noisy"
        if self.round < self.rounds:
            return "not all rounds yet"
        if len(ours) < 3 or len(theirs) < 3 or len(ours) != len(theirs):
            return "too few rounds"
        far = self.part == "stock" and (max(ours) <= min(theirs) / 2 or min(ours) >= 2 * max(theirs))
        summarize = bench()
        budget = summarize.noise_budget(what)
        if not far and any(summarize.spread(v, budget)["noisy"] for v in (ours, theirs)):
            return "too noisy"
        ratio = statistics.median(ours) / statistics.median(theirs)
        if abs(ratio - 1) < 0.05 or not (min(ours) > max(theirs) or max(ours) < min(theirs)):
            return "level or not shown"
        better = (ratio > 1) == what.split(", median of")[0].endswith(MORE_IS_BETTER)
        return f"**{'better' if better else 'worse'}**"

    def table(self):
        counting = COUNT.get(self.part, "").splitlines()
        pairs = [(a, b) for a, b in AGAINST.items() if a in self.arms and b in self.arms]
        text = [f"## {self.part}, {self.round} of {self.rounds} rounds, on {cpu_model()}, {os.cpu_count()} CPUs", ""]
        text += ["Median, and in parentheses each round. `qemu` is patched QEMU without KVM, `soft` simee's own CPU as a user without KVM gets it, "
                 "`soft-NAME` simee's own CPU of the branch NAME. The rows that count come first; what better and worse mean was fixed before "
                 "the first run (the top of .github/x86-use.py).", ""]
        text += ["| | " + " | ".join(self.arms) + "".join(f" | {a} / {b} | " for a, b in pairs) + " |", "|---" * (len(self.arms) + 2 * len(pairs) + 1) + "|"]
        names = dict.fromkeys(w for _, _, w, _ in self.samples)
        rows = [w for w in counting if w in names] + [None] + [w for w in names if w not in counting]
        for what in rows:
            if what is None:
                text.append("| *Only to explain:*" + " |" * (len(self.arms) + 2 * len(pairs) + 1))
                continue
            got = {a: self.rounds_of(a, what) for a in self.arms}
            mid = {a: statistics.median(v) for a, v in got.items() if v}
            cells = [f"{mid[a]:.4g} ({', '.join(f'{v:.4g}' for v in got[a])})" if a in mid else "none" for a in self.arms]
            for i, a in enumerate(self.arms):
                if words := [f"round {r}: {v}" for r, b, w, v in self.samples if b == a and w == what and isinstance(v, str)]:
                    cells[i] += f"; {', '.join(words)}"
            for a, b in pairs:
                known = a in mid and mid.get(b)
                cells.append(f"{mid[a] / mid[b]:.2f}" if known else "")
                cells.append(self.verdict(a, what, got[a], got[b]) if known and what in counting else "")
            text.append(f"| {what} | " + " | ".join(cells) + " |")
        text += ["", *(f"- the row `{w}` has no number at all" for w in counting if w not in names)]
        for what, arms in self.notes.items():
            text += ["", f"**{what}**", ""]
            text += [f"- {a}: " + "; ".join(f"{t} (x{n})" if n > 1 else t for t, n in found.items()) for a, found in arms.items()]
        if self.boots:
            worst = max(self.boots, key=lambda b: b["steal_percent"])
            waited = [b["gate"] for b in self.boots if b["gate"] != "passed"]
            text += ["", f"**The host**: {len(self.boots)} boots, all behind the quiet gate, {len(waited)} of them after a wait; most steal in one: "
                     f"{worst['steal_percent']:.2f} % of the CPU time ({worst['name']}). Each boot is in boots.tsv."]
            if short := self.short_of_memory():
                text += ["", f"**The host's memory**: not the same all through, or too little, in {'; '.join(short)}"]
        if REPEATING:
            thrown = self.thrown()
            text += ["", f"**Thrown away for steal**, over {MOST_STEAL} % in a boot (cells, not boots): " + ", ".join(f"{a} {sum(t['arm'] == a for t in thrown)}" for a in self.arms), ""]
            text += [f"- round {t['round']}, {t['arm']}, try {t['try']}: " + ", ".join(f"{b['steal_percent']:.2f} %" for b in t["boots"]) for t in thrown]
            if noisy := self.too_noisy():
                text += ["", f"**Host too noisy**: the part ended, since {', '.join(noisy)} had {TRIES} tries. Nothing here may be claimed or published."]
        text += ["", "**What didn't work**", ""]
        text += [f"- round {r}, {a}, {w}: {t}" for r, a, w, t in self.broken] or ["- nothing"]
        (OUT / "table.md").write_text("\n".join(text) + "\n")
        if self.boots:
            keys = list(max(self.boots, key=len))
            (OUT / "boots.tsv").write_text("\n".join("\t".join(str(b.get(k, "")) for k in keys) for b in [dict(zip(keys, keys)), *self.boots]) + "\n")
        print("\n=== TABLE", *text, "=== END", sep="\n", flush=True)
        if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
            Path(summary).write_text("\n".join(text) + "\n")

    def short_of_memory(self):
        """The boots in which the host's memory changed, or was nearly all in use."""
        same = min(self.boots, key=lambda b: b["round"]).get("host_mb_first") if self.boots else None
        return [f"{b['name']} ({b['host_mb_first']} to {b['host_mb_last']} MB, at least {b['least_available_mb']} available)"
                for b in self.boots if b.get("changes") or b.get("least_available_mb", LEAST_MB) < LEAST_MB or b.get("host_mb_first") != same]

    def records(self):
        """A result and a host record for each row that counts, in the form of scripts/bench, and what `summarize.py check` says of them."""
        if not self.boots:
            return
        folder = OUT / "records"
        shutil.rmtree(folder, ignore_errors=True)
        folder.mkdir()
        gates = [b["gate"] for b in self.boots]
        steal_most = max(b["steal_percent"] for b in self.boots)
        gate = "passed before each of " + f"{len(gates)} boots, {sum(g != 'passed' for g in gates)} after a wait"
        if not all(g.startswith("passed") for g in gates):
            gate = "not passed before every boot"
        if short := self.short_of_memory():
            gate = f"the host's memory changed or ran short in {len(short)} boots: {short[0]}"
        if steal_most > MOST_STEAL:
            gate = f"steal: {steal_most:.2f} % of the CPU time of a boot, over {MOST_STEAL} %"
        if self.round < self.rounds:
            gate = f"only {self.round} of {self.rounds} rounds are there"
        if noisy := self.too_noisy():
            gate = f"host too noisy: {', '.join(noisy)} had {TRIES} tries"
        env = {**os.environ, "BENCH_GATE_STATUS": gate, "BENCH_SCRIPT": str(Path(__file__).resolve())}
        note = "; ".join(f"{a}: {', '.join(t)}" for a, t in self.notes.get("The guest's CPU, as emu says", {}).items())
        note += "".join(f". {what}: {', '.join(t for f in arms.values() for t in f)}" for what, arms in self.notes.items() if what in ("The builds", "The disk of the second boots"))
        results = []
        for what in COUNT.get(self.part, "").splitlines():
            slug = re.sub(r"[^a-z0-9]+", "-", what.lower()).strip("-")
            samples, result = folder / f"{slug}.tsv", folder / f"{slug}.json"
            lines = []
            for arm in self.arms:
                have = {r for r, a, w, _ in self.samples if a == arm and w == what}
                for r in range(1, self.round + 1):
                    values = [v for q, a, w, v in self.samples if (q, a, w) == (r, arm, what)]
                    lines.append(f"{r}\t{arm}\t{what}\t{statistics.median(values) if r in have else 'none'}\t\n")
            samples.write_text("".join(lines))
            # Its median would be of the rounds that went well.
            if without := [x.split("\t")[1] + " round " + x.split("\t")[0] for x in lines if not re.fullmatch(r"[\d.e+-]+", x.split("\t")[3])]:
                env["BENCH_GATE_STATUS"] = f"not to publish: no number of {', '.join(without)}; the gate itself: {gate}"
            else:
                env["BENCH_GATE_STATUS"] = gate
            made = subprocess.run([sys.executable, "-I", SUMMARIZE, "finish", "--name", f"x86-use-{self.part}", "--samples", str(samples),
                                   "--host-start", str(OUT / "host-start.json"), "--host-end", str(OUT / "host-end.json"), "--out", str(result),
                                   "--arms", ",".join(self.arms), "--args", self.part, "--note", note], env=env, capture_output=True, text=True)
            if made.returncode:
                say(f"no record of {what}: {made.stderr.strip()[-300:]}")
            results.append(str(result))
        said = subprocess.run([sys.executable, "-I", SUMMARIZE, "check", *results], capture_output=True, text=True)
        (OUT / "check.txt").write_text(said.stdout + said.stderr)
        print("\n=== CHECK", said.stdout.strip().replace(f"{folder}/", ""), "=== END", sep="\n", flush=True)

    # Boots.

    def disk(self, kept):
        shutil.rmtree(AVDS / "bench.avd", ignore_errors=True)
        subprocess.run(["cp", "-a", "--sparse=always", AVDS / f"bench.{kept}", AVDS / "bench.avd"], check=True)
        # What the last boot left to write back isn't this one's to pay for.
        subprocess.run(["sync"], check=True)

    def gate(self, name):
        """Waits for a quiet host, as every benchmark of scripts/bench does. Nothing of this run's own is running now."""
        env = {**os.environ, "BENCH_QUIET_WAIT": os.environ.get("BENCH_QUIET_WAIT", "900"), "BENCH_QUIET_WHO": name}
        # This process and what it started, and whoever waits for it.
        env["BENCH_QUIET_ALLOW_PIDS"] = f"{os.getpid()} {os.environ.get('BENCH_QUIET_ALLOW_PIDS', '')}".strip()
        said = subprocess.run(["bash", "scripts/bench/quiet.sh", "gate"], env=env, stdout=subprocess.PIPE, text=True)
        if said.returncode:
            sys.exit(f"{name}: this host didn't get quiet: what keeps it busy is above. Nothing is lost: start the same command again once it is idle.")
        return said.stdout.strip()

    def answers(self):
        """Whether Android says over adb that it booted."""
        try:
            return adb("shell", "getprop sys.boot_completed", timeout=30, check=False).strip() == "1"
        except subprocess.TimeoutExpired:
            return False

    def boot(self, name, arm, more=(), limit=None):
        """Starts `emu` and waits for a completed boot; seconds from its start, or None."""
        env, args, usable, says, emu = arm_of(arm)
        self.about_boot = {"round": self.round, "arm": arm, "name": name, "gate": self.gate(name) if self.gated else "no gate", "load": os.getloadavg()[0]}
        plain_qemu(arm == "qemu-plain")
        answer = kvm(usable)
        self.log, self.logcat = OUT / f"{name}.log", OUT / f"{name}.logcat"
        if self.checked:
            env = {**env, "EMU_X86_CHECK": self.checked}
        cmd = [str(emu), "-avd", "bench", "-port", "5554", *args, *more, "-cores", str(self.cpus), "-no-window", "-no-audio", "-no-boot-anim"]
        cmd += ["-no-snapshot-save", "-profile", "full", "-verbose", "-show-kernel", "-logcat-output", str(self.logcat)]
        if arm == "stock":
            # As scripts/tcg-bench.py starts it, whose figures docs/benchmarks.md has.
            cmd = [str(STOCK / "emulator/emulator"), "-avd", "bench", "-port", "5554", *args, "-cores", str(self.cpus), "-no-window", "-no-audio", "-no-boot-anim"]
            cmd += ["-gpu", "swiftshader_indirect", "-no-snapshot", "-no-metrics"]
            env = {**env, "ANDROID_HOME": str(STOCK), "ANDROID_SDK_ROOT": str(STOCK)}
        self.cpu_began, self.steal_began = None, steal()
        self.memory = Memory()
        with self.log.open("wb") as to:
            self.began = time.monotonic()
            self.emu = subprocess.Popen(cmd, stdout=to, stderr=to, env={**{k: v for k, v in os.environ.items() if not k.startswith("EMU_X86_")}, **env})
        self.completed = None
        if started := getattr(self, "started", None):
            # `perf` follows the threads there are: before the vCPU's own there is nothing to see.
            until = time.monotonic() + 30
            while not self.has_vcpu() and time.monotonic() < until:
                time.sleep(0.05)
            started()
        limit = limit or BOOT_LIMIT
        while time.monotonic() - self.began < limit and self.emu.poll() is None:
            if self.answers() if self.part == "stock" else b"emu: boot completed in" in self.log.read_bytes():
                self.completed = time.monotonic()
                break
            time.sleep(2 if self.part == "stock" else 0.05)
        self.about_boot["steal_percent_until_booted"] = round(100 * (steal() - self.steal_began) / (time.monotonic() - self.began) / os.cpu_count(), 3)
        text = self.log.read_text(errors="replace")
        line = next((x.strip() for x in text.splitlines() if "guest CPU" in x), "no line about the CPU")
        if arm == "stock":
            said = dict.fromkeys(x.strip()[:200] for x in text.splitlines() if re.search(r"accel|\bTCG\b|\bKVM\b|emulator version", x, re.I))
            line = f"the SDK emulator, started with -accel off; it says: {'; '.join(said) or 'nothing of it'}"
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
        with (WORK / "emu.pids").open("a") as to:
            to.write("".join(f"{p}\n" for p in children(self.emu.pid)))
        opened = sum("kvm" in h for h in held)
        say(f"{name}: CPU: {line} | open of /dev/kvm: {answer} | KVM files the processes hold: {opened}")
        if not re.search(says, line) or bool(opened) != usable:
            sys.exit(f"{name}: this isn't the CPU that {arm} is about")
        if (qemu := built_qemu(arm)) and qemu not in line:
            sys.exit(f"{name}: this isn't {qemu}")
        if arm == "qemu" and self.gated and "/simee/qemu/" not in line:
            sys.exit(f"{name}: this isn't the patched QEMU that simee installs")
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
        lasted, stolen = time.monotonic() - self.began, steal() - self.steal_began
        self.boots.append({**self.about_boot, "seconds": round(lasted, 1), "steal_s": round(stolen, 2), "steal_percent": round(100 * stolen / lasted / os.cpu_count(), 3), **self.memory.end()})
        if arm == "stock":
            self.stock_left()
        (WORK / "emu.pids").unlink(missing_ok=True)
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

    def stock_left(self):
        """The stock emulator leaves helpers running. They are ours to stop: their program is in this run's own SDK."""
        for sig in signal.SIGTERM, signal.SIGKILL:
            left = []
            for exe in Path("/proc").glob("[0-9]*/exe"):
                try:
                    if os.readlink(exe).startswith(f"{STOCK}/emulator/"):
                        left.append(int(exe.parent.name))
                except OSError:
                    pass
            for pid in left:
                try:
                    os.kill(pid, sig)
                except ProcessLookupError:
                    pass
            if left:
                time.sleep(5)

    def about(self, arm):
        """What the guest itself sees, once each boot."""

        def ask():
            host, guest = time.monotonic(), float(shell("cut -d' ' -f1 /proc/uptime"))
            self.clock = (host, guest)
            self.note(arm, "Guest: clock source", shell("su 0 cat /sys/devices/system/clocksource/clocksource0/current_clocksource").strip())
            self.note(arm, "Guest: ro.hw_timeout_multiplier", shell("getprop ro.hw_timeout_multiplier").strip() or "unset")
            self.note(arm, "Guest: CPU flags", shell("grep -m1 flags /proc/cpuinfo | cut -d: -f2").strip())
            self.note(arm, "Guest: CPUs, memory", shell("nproc; grep MemTotal /proc/meminfo").replace("\n", " ").strip())
            self.note(arm, "Guest: renderer", renderer(self.logcat.read_text(errors="replace") if self.logcat.exists() else shell("logcat -d")))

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
        """The disk of all second boots: a first boot of `maker`, with the apps installed."""
        by = AVDS / "bench.kept.by"
        if (AVDS / "bench.kept").exists():
            say(f"the disk of the second boots is there: {by.read_text().strip() if by.exists() else 'made by an earlier run'}")
            return
        self.disk("virgin")
        if self.boot("prepare", self.maker) is None:
            self.stop(self.maker)
            sys.exit(f"the boot of {self.maker}, which makes the disk, failed")
        time.sleep(60)
        if self.maker != "kvm":
            self.quiet(self.maker, 900)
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
        self.stop(self.maker)
        if self.broken:
            say(f"while the disk was made: {self.broken}")
        said = next(iter(self.notes["The guest's CPU, as emu says"][self.maker]))
        by.write_text(f"made by one first boot of `{self.maker}` ({said}), with the apps installed and started once; every arm's second boot starts from a copy of it\n")
        self.forget()
        (AVDS / "bench.avd").rename(AVDS / "bench.kept")

    def forget(self):
        self.samples.clear(), self.notes.clear(), self.broken.clear(), self.boots.clear()
        (OUT / "samples.tsv").unlink(missing_ok=True)

    def warm_up(self):
        """A boot of each arm that isn't counted, once after the host started: the files are in memory then for all alike."""
        done, now = OUT / "warm", Path("/proc/sys/kernel/random/boot_id").read_text()
        if done.exists() and done.read_text() == now:
            return
        for arm in self.arms:
            # `check` has no second boots, and this one of it checks nothing.
            self.disk("virgin" if self.part in ("check", "stock") else "kept")
            # A whole boot of the stock emulator takes most of an hour. Four minutes show that it starts, and read its files.
            took = self.boot(f"warm-{arm}", arm, limit=240 if arm == "stock" else None)
            if arm == "stock" and took is None and self.emu.poll() is None:
                took = 240
            say(f"warm-up, not counted: {arm}: {f'{took:.1f} s' if took else 'no completed boot'}")
            self.stop(arm)
            if took is None:
                sys.exit(f"{arm} doesn't boot: see {self.log}")
        self.forget()
        done.write_text(now)

    def part_stock(self, arm, name):
        """Both boots of an arm, the second one of the disk that the first one left."""
        self.disk("virgin")
        for which in "first", "second":
            if which == "second":
                subprocess.run(["sync"], check=True)
            took = self.boot(f"{name}-{which}", arm)
            if took is None:
                self.add(arm, f"{which} boot, s", f"over {BOOT_LIMIT}" if self.emu.poll() is None else f"ended by itself after {time.monotonic() - self.began:.0f} s")
                self.stop(arm)
                # What a boot that didn't complete left is still a disk that a user would start again.
                continue
            self.add(arm, f"{which} boot, s", took)
            self.add(arm, f"{which} boot, host CPU seconds", cpu_seconds(self.emu.pid))
            after = "" if which == "second" else "the first boot's "
            for start, what in ((60, "host CPU 60 to 120 s after a boot, cores"), (240, "idle: host CPU 240 to 300 s after a boot, cores")):
                time.sleep(max(0, self.completed + start - time.monotonic()))
                self.add(arm, after + what, self.cores(60))
            pss, peak = memory(self.emu.pid)
            self.add(arm, after + "memory: proportional set of all processes, MB", pss)
            self.add(arm, after + "memory: sum of the peaks of the resident sets, MB", peak)
            if self.emu.poll() is not None:
                self.broken.append((self.round, arm, name, f"the emulator ended within 300 s of its {which} boot"))
            self.about(arm)
            self.trying(arm, f"services 300 s after the {which} boot", lambda: self.note(arm, "Guest: is there a package, window and activity service", shell("for s in package window activity; do service check $s; done", timeout=120).replace("\n", "; ")))
            if which == "first":
                self.trying(arm, "shutting down", lambda: shell("sync; reboot -p", check=False, timeout=120))
                try:
                    self.emu.wait(120)
                except subprocess.TimeoutExpired:
                    pass
            self.stop(arm)

    def part_check(self, arm, name):
        """A first boot with the first runs of each block compared with the interpreter, and how many those were."""
        self.disk("virgin")
        self.checked = self.set["check"]
        try:
            took = self.boot(f"{name}-first", arm)
        finally:
            self.checked = ""
        if took is not None:
            self.add(arm, "first boot, s", took)
            self.add(arm, "first boot, host CPU seconds", cpu_seconds(self.emu.pid))
        self.lived(arm, name)
        self.stop(arm)
        text = self.log.read_text(errors="replace")
        if bad := re.search(r".*(?:went where the interpreter didn't|panicked at).*", text):
            self.broken.append((self.round, arm, "MISMATCH", bad[0][:300]))
        # A boot that didn't end in time compared for longer, so its counts say nothing beside another's.
        if took is None:
            return
        count = {}
        for what in ("checked", "checked_in_part", "rechecked", "blocks", "copied", "entries", "unlinked", "evictions"):
            if each := re.findall(rf"vcpu\d+ Counters {{[^}}]*?\b{what}: (\d+)", text):
                count[what] = sum(map(int, each))
                self.add(arm, f"counted: {what}, thousands", count[what] / 1000)
        if not count.get("checked") or not count.get("blocks"):
            raise SystemExit(f"{name}: emu's log says of no run that it was compared")
        self.add(arm, "runs compared, for each block made", count["checked"] / count["blocks"])
        self.add(arm, "runs compared only in part, % of them", 100 * count["checked_in_part"] / count["checked"])

    def answer_check(self):
        """By the rule at the top."""
        first, *others = self.arms
        for arm in others:
            row = "first boot, s"
            faster = self.verdict(arm, row, self.rounds_of(arm, row), self.rounds_of(first, row)).strip("*")
            mid = {}
            for a in first, arm:
                for what in "runs compared, for each block made", "runs compared only in part, % of them", "counted: checked, thousands", row:
                    got = self.rounds_of(a, what)
                    if not got:
                        say(f"COMPARED {arm}: no answer yet, {a} has no `{what}`")
                        return
                    mid[a, what] = statistics.median(got)
            each = mid[arm, "runs compared, for each block made"] / mid[first, "runs compared, for each block made"]
            part = mid[arm, "runs compared only in part, % of them"] - mid[first, "runs compared only in part, % of them"]
            total = mid[arm, "counted: checked, thousands"] / mid[first, "counted: checked, thousands"]
            bad = [b for b in self.broken if b[2] == "MISMATCH"]
            passes = faster == "better" and each >= 0.95 and part <= 1 and not bad
            text = (f"COMPARED {arm} with {first}: the time of a boot is {mid[arm, row] / mid[first, row]:.3f} of it ({faster}); runs compared for each block made: "
                    f"{each:.3f} of it; compared only in part: {part:+.3f} points; runs compared in all: {total:.3f} of it"
                    f"{' (UNDER 0.9: say why)' if total < 0.9 else ''}; mismatches: {len(bad)}: {'PASSES' if passes else 'FAILS'}")
            say(text)
            with (OUT / "table.md").open("a") as to:
                to.write(f"\n{text}\n")

    def part_unpatched(self, arm, name):
        """`boot`, and then swipes on the launcher."""

        def swiping(arm):
            self.api = Api(str(BIN / "simee"))
            try:
                shell("input keyevent KEYCODE_HOME")
                time.sleep(5)
                for run in ("first", "second"):
                    self.swipes(arm, f"launcher swipes, {run} run", "com.android.launcher3")
                    time.sleep(3)
            finally:
                self.api.close()

        self.part_boot(arm, name, swiping)

    def part_boot(self, arm, name, then=None):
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
        if then:
            self.trying(arm, "swipes", lambda: then(arm))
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
        if not data.exists() or data.stat().st_size != 64 << 20:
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
        if not data.exists() or data.stat().st_size != 64 << 20:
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

    @staticmethod
    def rule(what, first, other):
        """The rule of `pulls`: whether `other` passes against `first`, and the figures."""
        limit = 0.7 * statistics.median(first)
        low, base = (100 * sum(v < limit for v in x) / len(x) for x in (other, first))
        ratio = statistics.median(other) / statistics.median(first)
        return ratio >= 0.95 and low - base <= 5, (f"{what}: {len(other)}, median {statistics.median(other):.1f} MiB/s, {ratio:.3f} of "
                                                  f"the first arm's; {low:.1f}% under {limit:.0f} MiB/s, the first arm {base:.1f}%")

    def compared(self):
        """All boots together, by the rule at the top."""
        self.each = {}
        for _, arm, what, value in self.samples:
            if what.startswith("each adb "):
                self.each.setdefault((what.split(",")[0][9:], arm), []).append(value)
        early = self.part == "transfers" and self.round < self.rounds
        for what in "push", "pull":
            first = self.each.get((what, self.arms[0]))
            for arm in self.arms if first else ():
                if x := self.each.get((what, arm)):
                    passes, said = self.rule(f"{what} {arm}", first, x)
                    passes = "" if arm == self.arms[0] else ": no answer yet" if early else ": PASSES" if passes else ": FAILS"
                    say(f"COMPARED {said}{passes}")

    def answer_transfers(self):
        """By the rule at the top, once all rounds are there."""
        boots = {}
        for r, arm, what, value in self.samples:
            if what.startswith("each adb "):
                boots.setdefault(arm, {}).setdefault(r, {}).setdefault(what.split(",")[0][9:], []).append(value)
        if self.too_noisy() or any(len(boots.get(a, {})) < self.rounds or any(len(b.get(w, [])) != 40 for b in boots[a].values() for w in ("push", "pull")) for a in self.arms):
            return say("ANSWER: none, as not every arm has 40 pushes and 40 pulls of every round")
        joined = lambda some, what: [v for b in some for v in b[what]]  # noqa: E731
        first, passes, text = list(boots[self.arms[0]].values()), {}, []
        for arm in self.arms[1:]:
            each = [self.rule(f"{w} {arm}", joined(first, w), joined(boots[arm].values(), w)) for w in ("push", "pull")]
            passes[arm] = all(ok for ok, _ in each)
            text += [f"- {said}: {'passes' if ok else 'fails'}" for ok, said in each]
        equal, failed, ways = first + list(boots["soft-again"].values()), 0, 0
        for chosen in itertools.combinations(range(len(equal)), len(first)):
            one, other = [equal[i] for i in chosen], [equal[i] for i in range(len(equal)) if i not in chosen]
            ways += 1
            failed += not all(self.rule("", joined(one, w), joined(other, w))[0] for w in ("push", "pull"))
        text.append(f"- the boots of the two equal builds, divided in half in all {ways} ways: the rule fails in {100 * failed / ways:.1f} % of them")
        said = "NOT DECIDED: equal builds fail by this rule" if not passes["soft-again"] else "the copies PASS" if passes["soft-copies"] else "the copies FAIL"
        (OUT / "answer.md").write_text("\n".join([f"**{said}**, on {cpu_model()}, {self.rounds} rounds", "", *text]) + "\n")
        print("\n=== ANSWER", said, *text, "=== END", sep="\n", flush=True)

    def data(self):
        data = Path(os.environ["RUNNER_TEMP"]) / "64m"
        if not data.exists() or data.stat().st_size != 64 << 20:
            data.write_bytes(os.urandom(64 << 20))
        return str(data)

    def part_pulls(self, arm, name):
        """Transfers with 1 vCPU, 40 of each in one second boot: `ab` has three, which can all be slow ones."""
        self.cpus = 1

        def use(arm):
            data = self.data()
            for what, args in ("push", (data, "/data/local/tmp/64m")), ("pull", ("/data/local/tmp/64m", data + ".back")):
                each = []
                before, stolen, start = threads(self.emu.pid), steal(), time.monotonic()
                for _ in range(40):
                    began = time.monotonic()
                    adb(what, *args)
                    each.append(64 / (time.monotonic() - began))
                took, stolen, after = time.monotonic() - start, steal() - stolen, threads(self.emu.pid)
                say(f"{arm} {self.round} {what}: {' '.join(str(round(x)) for x in each)}")
                self.add(arm, f"adb {what}, MiB/s, median of 40 in a boot", statistics.median(each))
                self.add(arm, f"40 of adb {what}: seconds", took)
                self.add(arm, f"40 of adb {what}: the host's other guests took, s", stolen)
                for who in after:
                    self.add(arm, f"40 of adb {what}: {who}, s", after[who] - before[who])
                for one in each:
                    self.samples.append((self.round, arm, f"each adb {what}, MiB/s", one))

        self.used(arm, name, use)

    part_transfers = part_pulls

    def counting(self):
        """What emu counts in the pulls alone: boots with 200 of them, less boots that idle for as long. Nothing here is compared by time."""
        folder, pulls = OUT / "counting", 200
        folder.mkdir(exist_ok=True)
        self.cpus = 1
        for n in 1, 2:
            for arm in self.arms[n - 1:] + self.arms[: n - 1]:
                for kind in "pulls", "idle":
                    to = folder / f"{n}-{arm}-{kind}.json"
                    if to.exists():
                        continue
                    got = {}

                    def use(arm, kind=kind, got=got, n=n):
                        data = self.data()
                        adb("push", data, "/data/local/tmp/64m")
                        began = time.monotonic()
                        if kind == "pulls":
                            for _ in range(pulls):
                                adb("pull", "/data/local/tmp/64m", data + ".back")
                        else:
                            time.sleep(json.loads((folder / f"{n}-{arm}-pulls.json").read_text())["took"])
                        got["took"] = time.monotonic() - began

                    kept = self.samples, self.notes, self.broken, self.boots
                    self.samples, self.notes, self.broken, self.boots = [], {}, [], []
                    self.used(arm, f"count-{arm}-{n}-{kind}", use)
                    broken = self.broken
                    self.samples, self.notes, self.broken, self.boots = kept
                    said = re.search(r"vcpu0 Counters {([^{}\[]*)", self.log.read_text(errors="replace"))
                    if "took" not in got or not said:
                        return say(f"no counts of the pulls alone: {self.log.name} has none; {broken}")
                    got["counters"] = {k: int(v) for k, v in re.findall(r"(\w+): (\d+)", said[1]) if k != "spent"}
                    to.write_text(json.dumps(got))
        found = {(a, k): [json.loads((folder / f"{n}-{a}-{k}.json").read_text()) for n in (1, 2)] for a in self.arms for k in ("pulls", "idle")}
        text = ["What emu counts in one pull of 64 MiB: of each of two boots with 200 pulls, less the same arm's boot that idled for as long.", "",
                "| | " + " | ".join(self.arms) + " |", "|---" * (len(self.arms) + 1) + "|"]
        for what in found[self.arms[0], "pulls"][0]["counters"]:
            each = {a: [(p["counters"][what] - i["counters"][what]) / pulls for p, i in zip(found[a, "pulls"], found[a, "idle"])] for a in self.arms if what in found[a, "pulls"][0]["counters"]}
            if any(any(v) for v in each.values()):
                text.append(f"| {what} | " + " | ".join(", ".join(f"{v:.4g}" for v in each[a]) if a in each else "" for a in self.arms) + " |")
        text.append("| seconds a pull | " + " | ".join(", ".join(f"{p['took'] / pulls:.3f}" for p in found[a, "pulls"]) for a in self.arms) + " |")
        (OUT / "counting.md").write_text("\n".join(text) + "\n")
        print("\n=== COUNTED", *text, "=== END", sep="\n", flush=True)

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
        if (vendor := {"intel": "GenuineIntel", "amd": "AuthenticAMD", "epyc1": "EPYC 9V74", "amd1": "AuthenticAMD"}.get(self.part)) and vendor not in Path("/proc/cpuinfo").read_text():
            sys.exit(f"this host has {cpu_model()}: run the job again for another one")
        self.fix(start=True)
        if noisy := self.too_noisy():
            self.end_noisy(noisy)
        leftovers()
        if self.gated:
            grow()
        try:
            if self.part not in ("check", "stock"):
                self.prepare()
            if self.gated:
                self.warm_up()
            self.all_rounds()
            if self.part == "transfers":
                self.counting()
        finally:
            # A step that ended the run may have left its device.
            if getattr(self, "emu", None) and self.emu.poll() is None:
                self.emu.send_signal(signal.SIGINT)
                try:
                    self.emu.wait(45)
                except subprocess.TimeoutExpired:
                    self.emu.kill()
        if self.part in ("intel", "amd") and self.set["windows"]:
            # Which blocks ran, for those that count; no figure of time comes from these boots.
            counting = [a for a in self.set["loads"].split(",") if a]
            for arm in counting:
                for self.cpus in 1, 4:
                    self.part_count(arm, f"count-{arm}-{self.cpus}")


    def all_rounds(self):
        """Every arm in each round, each round beginning with the next one. What an earlier start finished stays as it is."""
        cells, host = OUT / "cells", OUT / "cpu"
        cells.mkdir(exist_ok=True)
        if host.exists() and host.read_text() != cpu_model():
            sys.exit(f"the rounds that are there were run on {host.read_text()}, and this is {cpu_model()}: start with an empty {OUT}")
        host.write_text(cpu_model())
        (OUT / "samples.tsv").unlink(missing_ok=True)
        if not (start := OUT / "host-start.json").exists():
            start.write_text(json.dumps(host_now()))
        for self.round in range(1, self.rounds + 1):
            turn = (self.round - 1) % len(self.arms)
            for arm in self.arms[turn:] + self.arms[:turn]:
                cell = cells / f"{self.round}-{arm}.json"
                while not cell.exists():
                    self.in_time()
                    self.one_try(cell, arm)
                self.take(cell)
            (OUT / "host-end.json").write_text(json.dumps(host_now()))
            self.end()

    def in_time(self, pause=0):
        """Ends the part where another try, a quarter longer than the longest so far, wouldn't be done before the job must end."""
        ends = float(os.environ.get("X86_USE_ENDS") or "inf")
        if time.time() + pause + 1.25 * self.longest > ends:
            (OUT / "host-end.json").write_text(json.dumps(host_now()))
            self.again()
            say("OUT OF TIME: not all rounds are there, so nothing here has a verdict or may be published")
            sys.exit(5)

    def one_try(self, cell, arm):
        """Runs a cell, and keeps it or throws it away: by the steal of its boots, and nothing else."""
        n = len(self.thrown(cell.stem)) + 1
        all_before = self.samples, self.notes, self.broken, self.boots
        self.samples, self.notes, self.broken, self.boots = [], {}, [], []
        began = time.monotonic()
        getattr(self, f"part_{self.part}")(arm, f"{self.part}-{arm}-{self.round}" + (f"-try{n}" if n > 1 else ""))
        self.longest = max(self.longest, time.monotonic() - began)
        got = {"samples": self.samples, "notes": self.notes, "broken": self.broken, "boots": self.boots}
        self.samples, self.notes, self.broken, self.boots = all_before
        most = max((b["steal_percent"] for b in got["boots"]), default=0)
        to = cell
        if REPEATING and most > MOST_STEAL:
            (OUT / "thrown").mkdir(exist_ok=True)
            to = OUT / "thrown" / f"{cell.stem}-try{n}.json"
            got = {"cell": cell.stem, "round": self.round, "arm": arm, "try": n, "ended": time.strftime("%FT%TZ", time.gmtime()), "most_steal_percent": most, **got}
        part = to.with_suffix(".part")
        part.write_text(json.dumps(got))
        part.rename(to)
        if to == cell:
            return
        say(f"THROWN AWAY {cell.stem}, try {n} of {TRIES}: {most:.2f} % steal in a boot, over {MOST_STEAL} %")
        if n >= TRIES:
            (OUT / "host-end.json").write_text(json.dumps(host_now()))
            self.end_noisy([cell.stem])
        self.in_time(60 * PAUSES[n - 1])
        say(f"again in {PAUSES[n - 1]} minutes")
        time.sleep(60 * PAUSES[n - 1])

    def end_noisy(self, cells):
        """The table and the records of what is there, none of it fit to publish, and the end with exit code 3."""
        self.again()
        say(f"HOST TOO NOISY: {', '.join(cells)} had {TRIES} tries, each with a boot over {MOST_STEAL} % steal")
        sys.exit(3)

    def again(self):
        """The table and the records from the files."""
        self.samples, self.notes, self.broken, self.boots = [], {}, [], []
        found = sorted((OUT / "cells").glob("*.json"))
        self.round = max((int(cell.name.split("-", 1)[0]) for cell in found), default=0)
        for one in found:
            self.take(one)
        self.end()

    def take(self, cell):
        got = json.loads(cell.read_text())
        self.samples += [tuple(x) for x in got["samples"]]
        self.broken += [tuple(x) for x in got["broken"]]
        self.boots += got["boots"]
        for what, arms in got["notes"].items():
            for arm, found in arms.items():
                for text, n in found.items():
                    kept = self.notes.setdefault(what, {}).setdefault(arm, {})
                    kept[text] = kept.get(text, 0) + n

    def end(self):
        """The table, the records and, for `pulls`, the answer."""
        by, builds = AVDS / "bench.kept.by", BIN / "builds"
        for what, file in ("The disk of the second boots", by), ("The builds", builds):
            if file.exists():
                lines = file.read_text().splitlines()
                if file == builds:
                    # A machine that ran another part has more.
                    lines = [x for x in lines if not (BIN / f"emu-{(name := x.split(' ')[0])}").exists() or f"soft-{name}" in self.arms]
                self.notes[what] = {"all": {" ".join(" ".join(lines).split()): 1}}
        # Those of an earlier start too, which `add` didn't write now.
        (OUT / "samples.tsv").write_text("".join("\t".join(map(str, x)) + "\n" for x in self.samples))
        shown = self.samples
        self.samples = [x for x in shown if not x[2].startswith("each adb ")]
        self.table()
        self.records()
        self.samples = shown
        self.compared()
        if self.part == "check":
            self.answer_check()
        if self.part == "transfers" and self.round == self.rounds:
            self.answer_transfers()


def cpu_model():
    said = subprocess.run(["lscpu"], capture_output=True, text=True).stdout
    return (re.search(r"Model name:\s*(.*)", said) or ["", "an unnamed CPU"])[1]


if __name__ == "__main__":
    use = Use(sys.argv[-1])
    if sys.argv[1] == "table":
        use.fix(start=False)
        use.again()
    else:
        use.run()
