#!/usr/bin/env python3
"""The boots of `.github/workflows/x86-boots.yml`, whose header says what they are and how to start them.

  plan             the settings in $MESSAGE, checked, as job outputs
  boots            one job's boots, what $TASK says, each with its logs and its signs of a crash under out/
  report <dir>     one table of every job's boots; fails when one failed or only simee's own CPU shows a sign
  again <dir>      looks for the signs in every boot's logs once more, after a change here, for another `report`
"""

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

DEFAULTS = {"ref": "work/x86-next", "cores": "4", "pairs": "10", "kvm": "3", "qemu": "1", "reboots": "1"}
NATIVE = {"EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64"}
ARMS = {
    "soft": ({**NATIVE, "EMU_X86_CPU": "soft"}, []),
    "kvm": (NATIVE, []),
    "qemu": ({"EMU_X86_BOARD": "qemu"}, ["-accel", "off"]),
}
COMPLETED = b"emu: boot completed in"
# Seconds. What Android waits for in vain, its watchdog included, it says within a minute or so.
BOOT, SETTLE, POWER_OFF = 600, 75, 120
OUT = Path("out")

KERNEL = re.compile(
    r"\bBUG\b|\bOops\b|\bWARNING\b|rcu\S* .*(stall|starved|expedited)|lockup|LOCKUP|blocked for more than|general protection"
    r"|segfault|traps: |unstable|Kernel panic|unable to handle|double fault|stack-protector|Call Trace|invalid opcode"
    r"|CPU\d+ failed|failed to come online|init: .*received signal (4|5|6|7|8|11)\b|critical process"
)
# Any line of the level F, but for ot-daemon's: it has its notices there. A signal 9 is how Android ends what it no longer needs.
LOGCAT = re.compile(
    r"FATAL EXCEPTION|Fatal signal|^\S+ \S+ +\d+ +\d+ F (?!ot-daemon: \[C\])|\*\*\* \*\*\* \*\*\*|\bANR in |am_anr|WATCHDOG|Blocked in (handler|monitor)|Watchdog: .*GOODBYE"
    r"|[Zz]ygote.* (died|exited due to signal (?!9\b))|VM exiting with result code (?!0\b)|System server process \d+ has died|am_wtf_fatal"
)
# What the kernel says of the CPU model at every boot. Told apart, for the host's CPU isn't the model of ours.
NOTES = re.compile(r"Spectre V2 : WARNING: Unprivileged eBPF|Speculative Return Stack Overflow: WARNING")
TOMBSTONE = re.compile(r"(\d+) +\d+ F DEBUG *: ?(.*)")
SERVER = "Entered the Android system server!"


def settings(message):
    found = dict(DEFAULTS)
    for line in message.splitlines():
        key, colon, value = line.partition(":")
        if colon and key.strip() in DEFAULTS:
            found[key.strip()] = value.strip()
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._/-]*", found["ref"]) or ".." in found["ref"]:
        sys.exit("ref: a branch or a commit")
    if not all(re.fullmatch(r"\d\d?", found[k]) for k in found if k != "ref") or not 1 <= int(found["cores"]) <= 16:
        sys.exit("cores, pairs, kvm, qemu and reboots are numbers")
    return found


def plan():
    found = settings(os.environ["MESSAGE"])
    pair = ["first", "second"]
    tasks = [{"name": f"soft-{n + 1}", "arm": "soft", "boots": pair} for n in range(int(found["pairs"]))]
    tasks += [{"name": f"soft-reboot-{n + 1}", "arm": "soft", "boots": ["first", "reboot"]} for n in range(int(found["reboots"]))]
    for arm in ("kvm", "qemu"):
        tasks += [{"name": f"{arm}-{n + 1}", "arm": arm, "boots": [*pair, "reboot"]} for n in range(int(found[arm]))]
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        out.write(f"ref={found['ref']}\ncores={found['cores']}\ntasks={json.dumps(tasks)}\n")
    print(json.dumps({"settings": found, "tasks": tasks}, indent=2))


def key(text):
    """A sign without what differs from boot to boot, to find it in another boot."""
    return re.sub(r"0x[0-9a-f]+|\b(?=[0-9a-f]*\d)[0-9a-f]{6,}\b|\d+", "#", text)


def tombstones(lines):
    """One line for each: whose, the signal, what it said and the innermost frames."""
    # Two that are written at once are of two processes.
    found, now = [], {}
    for line in lines:
        if not (m := TOMBSTONE.search(line)):
            continue
        said = m[2].strip()
        if said.startswith("*** ***") or m[1] not in now:
            now[m[1]] = []
            found.append(now[m[1]])
        frame = re.match(r"#0[0-4] pc \S+ +(.*)", said)
        if ">>> " in said or said.startswith(("signal ", "Abort message")):
            now[m[1]].append(said)
        elif frame:
            now[m[1]].append(re.sub(r" \(BuildId.*", "", frame[1]))
    return [" | ".join(parts)[:900] for parts in found]


def signs(kernel, logcat):
    """Every line that tells of a crash: what log it is from, and the line. A tombstone's lines are one sign."""
    found, seen = [], set()
    for line in kernel.splitlines():
        # The console and `dmesg` both have most lines.
        m = re.search(r"\[ *(\d+\.\d+)\](?:\[[^]]*\])? (.*)", line)
        if m and KERNEL.search(m[2]) and m.groups() not in seen:
            seen.add(m.groups())
            found.append(("kernel", m[0][:400]))
    lines = logcat.splitlines()
    for n, line in enumerate(lines):
        if LOGCAT.search(line) and not TOMBSTONE.search(line):
            if "FATAL EXCEPTION" in line:
                more = [m[1] for later in lines[n + 1 : n + 12] if (m := re.search(r" E AndroidRuntime: (.*)", later))]
                line = " | ".join([line, *more[:4]])
            if "ANR in " in line:
                more = [m[0] for later in lines[n + 1 : n + 6] if (m := re.search(r"Reason: .*", later))]
                line = " | ".join([line, *more[:1]])
            found.append(("logcat", line[:600]))
    found += [("tombstone", line) for line in tombstones(lines)]
    starts = [line for line in lines if SERVER in line]
    found += [("logcat", f"system_server started again: {line}") for line in starts[1:]]
    return found


def run(*cmd, seconds=60):
    try:
        return subprocess.run(cmd, timeout=seconds, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace").stdout
    except subprocess.TimeoutExpired as e:
        return f"{(e.stdout or b'').decode(errors='replace')}\n(no end after {seconds} s: {' '.join(cmd)[:120]})\n"


def adb(*args, seconds=60):
    return run(f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", "emulator-5554", *args, seconds=seconds)


def read(path):
    return path.read_text(errors="replace") if path.exists() else ""


def on_kvm(pid):
    """Whether process `pid` or one it started has a KVM guest: its file descriptors say so. `emu` ignores an `EMU_X86_CPU` it doesn't know of."""
    pids = [pid]
    for p in pids:
        for task in Path(f"/proc/{p}/task").glob("*/children"):
            pids += [int(c) for c in task.read_text().split()]
    for fd in [fd for p in pids for fd in Path(f"/proc/{p}/fd").iterdir()]:
        try:
            if os.readlink(fd).startswith("anon_inode:kvm-v"):
                return True
        except FileNotFoundError:
            # Closed by now.
            pass
    return False


class Emu:
    """One `emu`, from its start to its end: one boot, or two with a reboot between them."""

    def __init__(self, name, arm, cores):
        self.name, self.log, self.logcat = name, OUT / f"{name}.log", OUT / f"{name}.logcat"
        env, args = ARMS[arm]
        cmd = ["./emu", "-avd", "boots", "-port", "5554", "-cores", cores, *args, "-no-audio", "-verbose", "-show-kernel"]
        cmd += ["-logcat-output", str(self.logcat)]
        self.began = time.monotonic()
        with self.log.open("wb") as to:
            self.run = subprocess.Popen(cmd, stdout=to, stderr=to, env={**os.environ, **env})

    def logs(self):
        # It rolls over to `.1`.
        return read(self.log), read(self.logcat.with_name(self.logcat.name + ".1")) + read(self.logcat)

    def completed(self, times, since):
        """Seconds from `since` until the log has said it that many times; or why it doesn't."""
        while time.monotonic() - since < BOOT:
            if self.log.read_bytes().count(COMPLETED) >= times:
                return round(time.monotonic() - since, 1), None
            if self.run.poll() is not None:
                return None, f"emu ended by itself with {self.run.returncode}"
            time.sleep(0.1)
        return None, f"not completed after {BOOT} s"

    def diagnose(self, what):
        """What a hang looks like from outside, and from inside as far as the guest still answers."""
        print(f"{self.name}: {what}: looking at it", flush=True)
        packages = ["gdb", "linux-tools-common", f"linux-tools-{os.uname().release}"]
        run("sudo", "apt-get", "install", "-yq", "--no-install-recommends", *packages, seconds=180)
        pids = [self.run.pid]
        for pid in pids:
            for task in Path(f"/proc/{pid}/task").glob("*/children"):
                pids += [int(c) for c in task.read_text().split()]
        parts = [f"{what}\n"]

        def threads():
            for pid in pids:
                for task in sorted(Path(f"/proc/{pid}/task").iterdir()):
                    fields = (task / "stat").read_text().rsplit(")", 1)[1].split()
                    where = run("sudo", "cat", str(task / "wchan"), seconds=5).strip()
                    yield task.name, (task / "comm").read_text().strip(), fields[0], int(fields[11]) + int(fields[12]), where

        try:
            before = {t[0]: t[3] for t in threads()}
            time.sleep(3)
            parts.append("Threads: id, name, state, ticks of CPU in 3 s (300 is all of one), all ticks, waits in\n")
            parts += [f"{i:>8} {name:16} {state} {n - before.get(i, 0):4} {n:8} {where}\n" for i, name, state, n, where in threads()]
        except OSError as e:
            parts.append(f"threads: {e}\n")
        for pid in pids:
            for n in (1, 2):
                parts.append(f"\n=== gdb of {pid}, {n}\n")
                gdb = ["-ex", "set pagination off", "-ex", "thread apply all -s bt 30", "-ex", "thread apply all -s info registers rip rsp"]
                parts.append(run("sudo", "gdb", "-p", str(pid), "-batch", "-nx", *gdb, seconds=120))
                time.sleep(1)
        data = OUT / f"{self.name}.data"
        cmd = ["perf", "record", "-q", "-g", "-F", "499", "-e", "cpu-clock", "-p", ",".join(map(str, pids)), "-o", str(data), "--", "sleep", "5"]
        parts += ["\n=== perf\n", run("sudo", *cmd, seconds=60)]
        parts.append(run("sudo", "perf", "report", "-i", str(data), "--no-children", "-s", "comm,dso,sym", "--stdio", seconds=120)[:200_000])
        run("sudo", "rm", "-f", str(data))
        parts.append("\n=== the guest, if adb reaches it\n")
        state = adb("get-state", seconds=10)
        parts.append(state)
        if state.strip().endswith("device"):
            parts.append(adb("root", seconds=20))
            time.sleep(3)
            for ask in ("getprop | grep -E 'boot|init.svc'", "cat /proc/interrupts", "cat /proc/loadavg", "echo l > /proc/sysrq-trigger", "echo w > /proc/sysrq-trigger", "dmesg | tail -n 400"):
                parts += [f"\n$ {ask}\n", adb("shell", ask, seconds=20)]
        text = "".join(parts)
        (OUT / f"{self.name}.hang").write_text(text)
        kernel = [line for line in read(self.log).splitlines() if re.search(r"\[ *\d+\.\d+\]", line)][-40:]
        print("\n".join(["last kernel lines:", *(line[:250] for line in kernel), text[:40_000]]), flush=True)

    def collect(self, stage):
        """What the guest kept of its crashes. Its kernel's log goes to the signs too: the console may have lost lines."""
        adb("root")
        time.sleep(3)
        adb("wait-for-device")
        dmesg = adb("shell", "dmesg", seconds=60)
        (OUT / f"{self.name}-{stage}.dmesg").write_text(dmesg)
        (OUT / f"{self.name}-{stage}.dropbox").write_text(adb("shell", "dumpsys dropbox --print | head -c 4000000", seconds=120))
        up = adb("shell", "nproc; cat /sys/devices/system/clocksource/clocksource0/current_clocksource; cat /proc/interrupts; ls -l /data/tombstones /data/anr")
        (OUT / f"{self.name}-{stage}.state").write_text(up)
        for what in ("tombstones", "anr"):
            adb("pull", f"/data/{what}", str(OUT / f"{self.name}-{stage}.{what}"), seconds=120)
        return dmesg, (up.split() + ["?", "?"])[:2]

    def power_off(self):
        """The guest syncs, unmounts its data and ends the machine; the seconds that took, or what went wrong."""
        began = time.monotonic()
        adb("shell", "reboot -p", seconds=30)
        try:
            code = self.run.wait(POWER_OFF)
        except subprocess.TimeoutExpired:
            self.diagnose(f"no power-off after {POWER_OFF} s")
            self.kill()
            return None, f"no power-off after {POWER_OFF} s"
        return round(time.monotonic() - began, 1), f"emu ended with {code} at the guest's power-off" if code else None

    def kill(self):
        for sig in (signal.SIGINT, signal.SIGKILL):
            if self.run.poll() is None:
                self.run.send_signal(sig)
            try:
                self.run.wait(60)
                return
            except subprocess.TimeoutExpired:
                self.diagnose(f"emu didn't end by {sig.name}")


def boots():
    task, cores = json.loads(os.environ["TASK"]), os.environ["CORES"]
    OUT.mkdir(exist_ok=True)
    model = re.search(r"Model name:\s*(.*)", run("lscpu"))
    results, emu, bad = [], None, False

    def keep():
        (OUT / "results.json").write_text(json.dumps(results, indent=1))

    create = ["./emu", "-create-avd", "boots", "-sysdir", "system-images/android-36/default/x86_64", "-no-golden"]
    subprocess.run(create, check=True, stdout=subprocess.DEVNULL)
    for n, boot in enumerate(task["boots"]):
        # A reboot is one of the emu that is running.
        reboots = boot == "reboot"
        last = task["boots"][n + 1 : n + 2] != ["reboot"]
        result = {"task": task["name"], "arm": task["arm"], "boot": boot, "cpu": model[1] if model else "?", "failed": []}
        results.append(result)
        if bad:
            result["failed"].append("not run: the boot before it failed")
            keep()
            continue
        if reboots:
            log_was, logcat_was = map(len, emu.logs())
            since = time.monotonic()
            print(adb("reboot"), flush=True)
        else:
            emu, log_was, logcat_was = Emu(f"{task['name']}-{boot}", task["arm"], cores), 0, 0
            since = emu.began
        took, why = emu.completed(1 + reboots, since)
        result["completed"], dmesg = took, ""
        if why:
            bad = True
            result["failed"].append(why)
            if emu.run.poll() is None:
                emu.diagnose(why)
                emu.kill()
        elif on_kvm(emu.run.pid) != (task["arm"] == "kvm"):
            bad = True
            result["failed"].append("it runs on KVM" if task["arm"] != "kvm" else "it doesn't run on KVM")
            emu.kill()
        else:
            until = time.monotonic() + SETTLE
            while time.monotonic() < until and emu.run.poll() is None:
                time.sleep(1)
            if emu.run.poll() is None:
                dmesg, (result["cpus"], result["clock"]) = emu.collect(boot)
                if result["cpus"] != cores:
                    result["failed"].append(f"the guest has {result['cpus']} CPUs, not {cores}")
            if emu.run.poll() is not None:
                bad = True
                result["failed"].append(f"emu ended by itself with {emu.run.returncode} after the boot completed")
            elif last:
                result["power off"], why = emu.power_off()
                if why:
                    bad = True
                    result["failed"].append(why)
        log, logcat = emu.logs()
        log, logcat = log[log_was:], logcat[logcat_was:] if len(logcat) >= logcat_was else logcat
        result["failed"] += re.findall(r"(?m)^emu: guest fault: .*|^thread '.*' .*panicked at .*", log)
        # One for each machine that ended: a reboot's has the counters of the boot before too.
        result["counters"] = re.findall(r"simee's own x86-64 CPU: (vcpu.*)", log)
        result["signs"] = signs(log + "\n" + dmesg, logcat)
        keep()
        line = f"{task['name']} {boot}: completed {took}, power off {result.get('power off')}, {len(result['signs'])} signs, {result['failed'] or 'ok'}"
        print("\n".join([line, *(f"  {kind}: {text}" for kind, text in result["signs"]), *(f"  {c}" for c in result["counters"])]), flush=True)
        if result["failed"]:
            print("\n".join(line[:300] for line in log.splitlines()[-60:]), flush=True)
    if any(r["failed"] for r in results):
        sys.exit("a boot failed")


def report(directory):
    tasks, every = json.loads(os.environ["TASKS"]), []
    for task in tasks:
        # An artifact that is the only one comes without a directory of its own.
        path = Path(directory) / ("" if len(tasks) == 1 else f"boots-{task['name']}") / "results.json"
        got = json.loads(path.read_text()) if path.exists() else []
        have = {r["boot"] for r in got}
        none = {"task": task["name"], "arm": task["arm"], "cpu": "?", "failed": ["no result: its job ended first, or never ran"], "signs": []}
        every += got + [{**none, "boot": b} for b in task["boots"] if b not in have]
    for r in every:
        r.setdefault("signs", [])
    known = {}
    for r in every:
        if r["arm"] != "soft":
            for _, text in r["signs"]:
                known.setdefault(key(bare(text)), set()).add(r["arm"])
    text = [f"## API 36 with {os.environ['CORES']} vCPUs, {os.environ['REF']}", ""]
    text += ["| boot | CPU | completed, s | power off, s | clock | signs: also on KVM or QEMU | signs: only here | result |", "|---" * 8 + "|"]
    ours, theirs, notes = {}, {}, {}
    for r in every:
        split = [0, 0]
        for _, said in r["signs"]:
            at = key(bare(said))
            if NOTES.search(said):
                notes.setdefault(at, []).append((f"{r['task']} {r['boot']}", said))
                continue
            split[at not in known] += 1
            (theirs if at in known else ours).setdefault(at, []).append((f"{r['task']} {r['boot']}", said))
        cells = [f"{r['task']} {r['boot']}", r["cpu"], r.get("completed"), r.get("power off"), r.get("clock"), *split, "; ".join(r["failed"]) or "ok"]
        text.append("| " + " | ".join("" if c is None else str(c).replace("|", "/") for c in cells) + " |")
    groups = (("Only on simee's own CPU", ours), ("Android's own: also on KVM or QEMU", theirs), ("The kernel's notes on the CPU, no crash", notes))
    for title, group in groups:
        text += ["", f"### {title}: {len(group)} kinds", ""]
        for at, found in sorted(group.items(), key=lambda g: -len(g[1])):
            on = f", also {' and '.join(sorted(known[at]))}" if at in known else ""
            where = ", ".join(f"{b} ({n}x)" if n > 1 else b for b in dict.fromkeys(b for b, _ in found) if (n := sum(b == c for c, _ in found)))
            text += [f"- {len(found)}x{on}: {where}", "", "  ```", f"  {found[0][1]}", "  ```"]
    failed = [f"{r['task']} {r['boot']}: {'; '.join(r['failed'])}" for r in every if r["failed"]]
    text += ["", f"{len(every)} boots, {len(failed)} failed, {len(ours)} kinds of sign only on simee's own CPU."]
    print("=== TABLE", *text, "=== END", sep="\n", flush=True)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        Path(summary).write_text("\n".join(text)[:1_000_000] + "\n")
    if failed or ours:
        sys.exit("\n".join([*failed, *(f"only on simee's own CPU: {found[0][1]}" for found in ours.values())]))


def again(directory):
    """A reboot's logs are the ones of the `emu` before it, so its signs stay as its job found them, and so do that boot's."""
    for path in Path(directory).glob("**/results.json"):
        results = json.loads(path.read_text())
        for n, r in enumerate(results):
            if "reboot" in [r["boot"], *(later["boot"] for later in results[n + 1 : n + 2])]:
                continue
            log = path.with_name(f"{r['task']}-{r['boot']}.log")
            dmesg, logcat = log.with_name(f"{log.stem}-{r['boot']}.dmesg"), log.with_suffix(".logcat")
            r["signs"] = signs(read(log) + "\n" + read(dmesg), read(log.with_suffix(".logcat.1")) + read(logcat))
        path.write_text(json.dumps(results, indent=1))


def bare(text):
    """Without the time, process and thread that a line of a log begins with."""
    return re.sub(r"^(\[ *[\d.]+\](\[[^]]*\])?|(system_server started again: )?\d\d-\d\d [\d:.]+ +\d+ +\d+) ", "", text)


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["plan"]:
            plan()
        case ["boots"]:
            boots()
        case ["again", directory]:
            again(directory)
        case ["report", directory]:
            report(directory)
        case _:
            sys.exit(__doc__)
