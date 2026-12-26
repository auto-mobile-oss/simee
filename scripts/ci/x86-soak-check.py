#!/usr/bin/env python3
"""Reads the logs of `.github/workflows/x86-soak.yml` and says, by named rules, whether Android was well on simee's own
x86-64 CPU (#4841), beside the same on a control, KVM or QEMU:

  x86-soak-check.py soak [--runs <the plan's jobs, JSON>] <dir>...     what scripts/ci/x86-soak.py wrote, a directory a shard
  x86-soak-check.py images [--runs <JSON>] <dir>...                    what scripts/ci/x86-image-boots.sh wrote

Prints Markdown. Exits 0 if everything passes, 1 if not, 2 if there was nothing to read. A job, an arm or a log that is
missing fails; a rule with too little to go by says so and is counted under the table.

A failure is known by its rule, its process and its cause (an abort message, a Java exception, the function on top),
without numbers and addresses. One that a control has too is the image's own: listed, but not the translator's. KVM with a part
of a CPU (`kvm@12`) excuses nothing: it is told beside the failure, but its guest's kernel stalls for tens of seconds, which
no slow CPU does to it.
"""

import gzip
import hashlib
import importlib.util
import json
import math
import re
import statistics
import sys
import time
from collections import Counter
from dataclasses import dataclass, field
from datetime import datetime
from pathlib import Path

# --- Failures ---------------------------------------------------------------------------------------------------------


@dataclass
class Event:
    rule: str
    who: str  # the process, step or file
    why: str  # the cause, without numbers
    line: str  # as the log has it
    when: str = ""
    boot: object = "-"
    pid: int = 0
    at: float = 0.0  # guest time in seconds, to tell one crash that several logs have
    vague: bool = False  # only a signal is known, not its cause
    arm: str = ""
    shard: str = ""


def plain(text, most=160):
    """What stays the same when it happens again."""
    text = re.sub(r"\{[^{}]*\}", "{}", text)
    text = re.sub(r"\b0x[0-9a-fA-F]+\b|\b[0-9a-f]{8,}\b", "#", text)
    return re.sub(r"\s+", " ", re.sub(r"\d+", "#", text)).strip()[:most]


def base(process):
    """`/system/bin/surfaceflinger` and `surfaceflinger -x` are one process."""
    return (process.split() or ["?"])[0].rsplit("/", 1)[-1]


def same_process(a, b):
    """The kernel keeps 15 characters of a name: the first of a program's, the last of an app's."""
    a, b = base(a), base(b)
    if len(a) > len(b):
        a, b = b, a
    return a == b or (len(a) == 15 and (b.startswith(a) or b.endswith(a)))


def named(e):
    """The same failure under the rule that is its own, if it has one: what is known of it is in RULES."""
    if e.rule == "native-crash" and base(e.who) == "bootanimation" and "destroyed mutex" in e.line:
        e.rule = "bootanimation-mutex"
    elif e.rule == "native-crash" and "HCI timeout" in e.line:
        e.rule, e.why = "bluetooth-hci", HCI
    elif e.rule == "native-crash" and "Can't start stack" in e.why:
        # How far Bluetooth had come in its time is another part of it each time.
        e.why = "StartEverything: Can't start stack"
    elif e.rule == "java-crash" and "Lost network stack" in e.line:
        e.rule, e.why = "network-stack", "lost"
    elif e.rule == "anr" and (m := re.search(r"executing service (\S+?),? ", e.line + " ")):
        e.rule, e.who, e.why = "service-timeout", m[1], "executing service"
    return e


def same(a, b):
    return a.rule == b.rule and a.why == b.why and same_process(a.who, b.who)


def once(events):
    """One crash is in logcat, a tombstone and the dropbox, which every later boot has again: the one that says most."""
    out = []
    for e in sorted(map(named, events), key=lambda e: e.vague):
        twin = next(
            (o for o in out if ((o.rule, o.pid) == (e.rule, e.pid) if e.pid and o.pid else same(e, o)) and abs(o.at - e.at) < 300), None
        )
        if twin is None:
            out.append(e)
        elif isinstance(e.boot, int) and isinstance(twin.boot, int):
            twin.boot = min(twin.boot, e.boot)
    return sorted(out, key=lambda e: e.at)


def vulkan_order(text):
    """Whether `debuggerd -b` of an app, or Android's report that it doesn't respond, shows the deadlock of the guest's Vulkan driver with gfxstream's order of commands.

    One thread submits and waits for the host's answer with the driver's lock held. Another has the number that the host
    waits for, and waits for that lock before it sends. Both have to be there, in one process.
    """
    for process in re.split(r"(?m)^(?:==== stacks of |-----  ?pid )", text):
        threads = re.split(r'(?m)^"[^"\n]*" ', process)[1:]
        submits = any("::on_vkQueueSubmit" in t and "VkEncoder::vkQueueWaitIdle" in t and "AddressSpaceStream::" in t for t in threads)
        holds = any("recursive_mutex::lock" in t and "DestroyMapping::mapHandles_" in t and "VkEncoder::vk" in t for t in threads)
        if submits and holds:
            return True
    return False


# --- Logs -------------------------------------------------------------------------------------------------------------

LOGCAT = re.compile(r"(\d\d-\d\d \d\d:\d\d:\d\d\.\d+) +(\d+) +(\d+) ([VDIWEF]) (.*?) *: (.*)")
HCI = "a command to the Bluetooth controller had no answer in time"
FATAL = re.compile(r"Fatal signal \d+ \((\w+)\).* in tid \d+ \(.*?\), pid (\d+) \((.*?)\)")
APP = "dev.simee.soak"
PLANTED = (("java-crash", "performLaunchActivity"), ("native-crash", "SIGSEGV in kill"))
SERVER = "Entered the Android system server!"
# What takes zygote, and so system_server, with it when it dies.
CORE = ("zygote", "zygote_secondary", "surfaceflinger", "servicemanager", "hwservicemanager", "netd")
KERNEL = re.compile(r"\[ *(\d+\.\d+)\](?:\[ *[TC]\d+\])? (.*)")
# Each at the start of a message: a mitigation's notice has "WARNING:" further in on a healthy boot, and every
# "installed" has a "stall".
FAULT = re.compile(
    r"Kernel panic|kernel BUG at|BUG: (?!workqueue lockup|soft lockup)|Oops\b|general protection fault"
    r"|Unable to handle kernel|double fault|invalid opcode: |divide error: |stack segment: "
)
WARNING = re.compile(
    r"WARNING: |(rcu: )?INFO: \S+ .*(detected stall|detected expedited stall)|INFO: task .* blocked for more than"
    r"|(watchdog: )?BUG: soft lockup|watchdog: Watchdog detected hard LOCKUP|BUG: workqueue lockup"
)
UNSTABLE = re.compile(r"clocksource: .*[Mm]arking clocksource 'tsc.* unstable|tsc: Marking TSC unstable|Measured \d+ cycles TSC warp")
# A program that a signal ended, and that had no handler to say so itself.
TRAP = re.compile(r"(?:traps: )?(\S+)\[(\d+)\]:? (segfault at|trap \D+|general protection)")
EMU = re.compile(r"emu: guest fault: .*|thread '.*' (\(\d+\) )?panicked at .*")
DROPBOX = re.compile(r"(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d) (\S+) \((.*)\)$")


def read(path):
    data = path.read_bytes()
    return (gzip.decompress(data) if path.suffix == ".gz" else data).decode("utf-8", "replace").replace("\r", "")


def seconds(text):
    """Of `12-25 05:58:35.860` or `2026-12-25 05:58:35.86`, in some year or other: only differences count."""
    text = re.sub(r"^\d{4}-", "", text)
    try:
        return datetime.strptime("2024-" + text[:14], "%Y-%m-%d %H:%M:%S").timestamp()
    except ValueError:
        return 0.0


# Frames that every abort has on top.
ABORTING = re.compile(
    r"abort\b|__fortify_fatal|__android_log|__cxa_|std::terminate|(android::base|google)::\S*Log|art::Runtime::Abort|syscall|tgkill"
)


def frame(lines):
    """The function that a native backtrace is about."""
    found = []
    for line in lines:
        if m := re.search(r"#\d+ pc [0-9a-f]+ +(\S+)(?: \((.*)\))?", line):
            name = "" if (m[2] or "").startswith("BuildId") else (m[2] or "").split(") (BuildId")[0]
            name = re.sub(r"( \(\.__uniq[\d.]*\))?(\+\d+)?$", "", name)
            found.append(name or base(m[1]))
        elif found:
            break
    return next((f for f in found if not ABORTING.match(f)), found[0] if found else "")


def tombstone(lines, when="", boot="-"):
    """A crash as debuggerd writes it, to logcat, a tombstone or the dropbox alike."""
    text = "\n".join(lines)
    who = re.search(r"pid: (\d+),.*>>> (.*?) <<<", text)
    if not who:
        return None
    stamp = re.search(r"Timestamp: (\S+ [\d:.]+)", text)
    abort = re.search(r"Abort message: '?(.*?)'?$", text, re.M)
    signal = re.search(r"signal \d+ \((\w+)\)", text)
    why = plain(abort[1]) if abort else f"{signal[1] if signal else 'crash'} in {plain(frame(lines)) or '?'}"
    when = when or (stamp[1][5:19] if stamp else "")
    said = f"{who[2]}: {abort[1] if abort else why}"
    return Event("native-crash", who[2], why, said, when, boot, int(who[1]), seconds(stamp[1] if stamp else when))


def exception(lines):
    """A Java exception and the first of its frames, without the message: that has names and numbers of the moment."""
    kind = next((m[1] for line in lines if (m := re.match(r"\s*([\w$]+(?:\.[\w$]+)+)(?::|$)", line)) and not line.startswith("Process:")), "?")
    top = next((m[1] for line in lines if (m := re.match(r"\s*at ([\w$.<>]+)", line))), "?")
    return f"{kind} at {top}"


def logcat(text, boot="-"):
    """(what failed, whether the start is lost)"""
    out, dumps, said, java, anr, hci = [], {}, {}, {}, {}, {}
    server = cause = None
    begins = kernel = False
    lines = text.splitlines()
    for line in lines:
        m = LOGCAT.match(line)
        if not m:
            continue
        when, pid, tid, level, tag, message = m[1], int(m[2]), int(m[3]), m[4], m[5], m[6]
        kernel = kernel or pid == 0
        if tag == "DEBUG" and level == "F":
            if message.startswith("*** ***"):
                dumps[pid, when] = dumps[pid] = []
            dumps.setdefault(pid, []).append(message)
        elif f := FATAL.search(message) if tag == "libc" else None:
            told = said.get(tid)
            why = plain(told[1]) if told and seconds(when) - told[0] < 10 else f"{f[1]}, cause unknown"
            line = f"{told[1]}; {message}" if told else message
            # The process goes down for it, in this thread or another.
            if int(f[2]) in hci:
                hci[int(f[2])].line += "; " + re.sub(r"\S+\.cc:\d+ ", "", line)
                continue
            out.append(Event("native-crash", f[3], why, line, when, boot, int(f[2]), seconds(when), vague=True))
        elif level == "F":
            # What a thread says before it aborts.
            said[tid] = (seconds(when), message)
        elif tag == "AndroidRuntime" and "FATAL EXCEPTION" in message:
            java[pid, tid] = [when, message]
        elif tag == "AndroidRuntime" and (pid, tid) in java and level == "E":
            java[pid, tid].append(message)
            java[pid, tid, java[pid, tid][0]] = java[pid, tid]
        elif tag == "ActivityManager" and message.startswith("ANR in "):
            anr[tid] = Event("anr", message[7:].split()[0], "?", message, when, boot, 0, seconds(when))
            out.append(anr[tid])
        elif tag == "ActivityManager" and tid in anr:
            if message.startswith("PID: ") and message[5:].strip().isdigit():
                anr[tid].pid = int(message[5:])
            elif message.startswith("Reason: "):
                e = anr.pop(tid)
                e.why, e.line = plain(message[8:]), f"{e.line}: {message[8:]}"
        elif m := re.match(r"Timeout executing service: ServiceRecord\{\S+ \S+ ([^\s}]+)", message) if tag == "ActivityManager" else None:
            out.append(Event("service-timeout", m[1], "executing service", message, when, boot, 0, seconds(when), vague=True))
        elif m := re.match(r"Killing (\d+):(\S+?)/\S+ .*: bg anr", message) if tag == "ActivityManager" else None:
            for e in [e for e in out if e.rule == "anr" and e.pid == int(m[1])][-1:]:
                e.line += f"; killed for it at {when[6:14]}: bg anr"
        elif m := re.search(r"on_hci_timeout: Timed out waiting for (\w+).* for (\d+ms)", message) if tag == "bluetooth" else None:
            if pid not in hci:
                hci[pid] = Event("bluetooth-hci", "com.android.bluetooth", HCI, message.split("on_hci_timeout: ")[1], when, boot, pid, seconds(when))
                out.append(hci[pid])
        if "WATCHDOG KILLING SYSTEM PROCESS" in message:
            cause = "watchdog: " + plain(message.split("PROCESS", 1)[1].strip(" :"))
        elif tag == "AndroidRuntime" and server and pid == server[0] and "Lost network stack" in message:
            cause = "Lost network stack"
        elif m := re.match(r"Service '(\w+)' \(pid \d+\) (received signal \d+|exited with status \d+)", message) if tag == "init" else None:
            if m[1] in CORE and server and not cause:
                cause = f"{m[1]} {m[2]}"
        # A release image (Play, TV, Wear) keeps the kernel's lines out of logcat. There a boot begins with vold, which
        # doesn't end with system_server.
        elif (pid == 0 and message.startswith("Linux version")) or (tag == "vold" and re.match(r"Vold \S+ .*firing up", message)):
            server = cause = None
            begins = begins or pid != 0
        elif tag == "SystemServer" and message.startswith(SERVER) and server != (pid, when):
            if server:
                why = cause or "no reason found"
                out.append(Event("system-server", "system_server", why, f"started again: {why}", when, boot, pid, seconds(when)))
            server, cause = (pid, when), None
    for key, block in dumps.items():
        if isinstance(key, tuple) and (e := tombstone(block, key[1], boot)):
            out.append(e)
    for key, block in java.items():
        if len(key) == 3:
            when, title, *rest = block
            process = next((m[1] for r in rest if (m := re.match(r"Process: ([^,]+)", r))), "system_server")
            why = exception(rest)
            line = f"{process}: {next((r for r in rest if why.split()[0] in r), title)}"
            out.append(Event("java-crash", process, why, line, when, boot, key[0], seconds(when)))
    return out, bool(lines) and "Linux version" not in text and (kernel or not begins)


# The rule of an entry of the dropbox that lost its contents, by its tag's end; a process with a name is in logcat too.
LOST = (("native_crash", "native-crash"), ("_app_crash", "java-crash"), ("system_server_crash", "java-crash"), ("_anr", "anr"))
NOBODY = "a process without a name"


def dropbox(text, boot="-"):
    """(what failed, entries, entries the text says it has)"""
    out, entries = [], []
    for line in text.splitlines():
        if m := DROPBOX.match(line):
            entries.append((m[1], m[2], []))
        elif entries:
            entries[-1][2].append(line)
    for stamp, tag, body in entries:
        # Android throws away what is in old entries: then nothing here says whose it was.
        if f"{stamp} {tag} (contents lost)" in text:
            if rule := next((r for end, r in LOST if tag.endswith(end)), None):
                out.append(Event(rule, NOBODY, "contents lost", f"{tag}, whose contents Android threw away, and logcat has none of then", stamp[5:], boot, 0, seconds(stamp[5:])))
            continue
        when, whole = stamp[5:], "\n".join(body)
        process = re.search(r"(?m)^Process: (\S+)", whole)
        pid = re.search(r"(?m)^PID: (\d+)", whole)
        who, pid = process[1] if process else "system_server", int(pid[1]) if pid else 0
        if tag == "SYSTEM_TOMBSTONE" or tag.endswith("native_crash"):
            if e := tombstone(body, boot=boot):
                e.when = e.when or when
                e.at = e.at or seconds(when)
                out.append(e)
        elif tag.endswith(("_app_crash", "system_server_crash")):
            why = exception(body)
            line = next((b for b in body if why.split()[0] in b), whole[:200])
            out.append(Event("java-crash", who, why, f"{who}: {line}", when, boot, pid, seconds(when)))
        elif tag.endswith("_anr"):
            subject = re.search(r"(?m)^Subject: (.*)", whole)
            said = subject[1] if subject else "?"
            out.append(Event("anr", who, plain(said), f"ANR in {who}: {said}", when, boot, pid, seconds(when), vague=not subject))
        elif tag == "system_server_watchdog":
            subject = re.search(r"(?m)^Subject: (.*)", whole)
            said = subject[1] if subject else "?"
            out.append(Event("watchdog", "system_server", plain(said), f"watchdog: {said}", when, boot, pid, seconds(when)))
    counted = re.search(r"(?m)^Drop box contents: (\d+) entries", text)
    return out, len(entries), int(counted[1]) if counted else 0


def anr_file(text, boot, name=""):
    """An `anr_*` file. Android writes one too when its watchdog has waited half its time, which nobody is killed for."""
    m = re.search(r"-{5} pid (\d+) at (\S+ [\d:.]+)", text)
    subject = re.search(r"(?m)^Subject: (.*)", text)
    if not m:
        # A process that never got to give its stacks: the subject names it or its receiver, the file's name says when.
        who = re.search(r"ProcessRecord\{\S+ (?P<pid>\d+):(?P<who>[\w.:]+)/|\bcmp=(?P<app>[\w.]+)/", subject[1]) if subject else None
        at = re.search(r"anr_(\d{4}-\d\d-\d\d)-(\d\d)-(\d\d)-(\d\d)", name)
        if not who or not at:
            return None
        when = f"{at[1]} {at[2]}:{at[3]}:{at[4]}"
        # The system's own receivers are in the package `android`, which logcat calls `system`.
        pid, who = int(who["pid"] or 0), who["who"] or ("system" if who["app"] == "android" else who["app"])
        return Event("anr", who, plain(subject[1]), f"ANR in {who}: {subject[1]}", when[5:], boot, pid, seconds(when))
    who = re.search(r"(?m)^Cmd ?line: (\S+)", text)
    who, said = who[1] if who else "?", subject[1] if subject else "stack traces only"
    return Event("anr", who, plain(said), f"ANR in {who}: {said}", m[2][5:19], boot, int(m[1]), seconds(m[2]), vague=not subject)


def console(text, boot="-"):
    """What the guest's kernel and emu complained of: (what failed, how often the guest reset)"""
    out, last = [], {}
    lines = [(float(m[1]), m[2]) for line in text.splitlines() if (m := KERNEL.search(line))]
    for i, (up, message) in enumerate(lines):
        rule = "kernel-warning" if WARNING.match(message) else "kernel-fault" if FAULT.match(message) else ""
        rule = "tsc-unstable" if UNSTABLE.match(message) else rule
        if not rule:
            if m := TRAP.match(message):
                out.append(Event("kernel-trap", m[1], plain(m[3]), message, f"up {up:.0f} s", boot))
            continue
        # An oops is several such lines, and a panic follows it.
        if -1 < up - last.get(rule, -10) < 5:
            last[rule] = up
            continue
        last[rule] = up
        at = re.search(r"([\w.]+)\+0x[0-9a-f]+/0x", message)
        near = " ".join(m for _, m in lines[i : i + 40])
        at = at or re.search(r"RIP: \w+:([\w.]+)\+0x", near) if rule == "kernel-fault" or message.startswith("WARNING") else None
        why = plain(re.sub(r" (at|PID:|CPU:).*", "", message)) + (f" in {at[1]}" if at else "") if rule != "tsc-unstable" else "went back between CPUs" if "warp" in message else "unstable"
        out.append(Event(rule, "kernel", why, message, f"up {up:.0f} s", boot))
    for line in text.splitlines():
        if m := EMU.search(line):
            out.append(Event("emu-fault", "emu", plain(m[0]), m[0], "", boot))
    return out, len(re.findall(r"emu: stopped after [\d.]+s: Reset", text))


# --- Markdown ---------------------------------------------------------------------------------------------------------


def cell(text, most=0):
    """A log's text as a table's: it can't end the cell, the row or the code around it."""
    text = "".join(c if c.isprintable() else " " for c in str(text))
    text = text[:most] + "…" if most and len(text) > most else text
    return text.replace("\\", "\\\\").replace("|", "\\|")


def code(text, most=200):
    text = cell(text, most).replace("`", "'").replace("\\\\", "\\").strip()
    return f"`{text}`" if text else ""


def table(rows):
    lines = ["| " + " | ".join(r) + " |" for r in rows]
    return [lines[0], "|---" * len(rows[0]) + "|", *lines[1:]]


# --- A soak -----------------------------------------------------------------------------------------------------------

STEPS = ("launch", "rotate", "install", "uninstall", "webview", "press", "frames", "sound", "camera", "files")
WHATS = {"boot": "boot", "reboot": "reboot", "stop": "stop", "shell": "answers", "emu": "answers", "plant": "complete", "store": "complete", "stretch": "complete", "trim": "complete", "kept": "complete", "cpu": "cpu", "page": "webview"}
WHATS |= {s: s for s in STEPS}
# The rules in the table's order, and what each means.
RULES = {
    "complete": "every job ran to its end and left its logs",
    "cpu": "each arm runs on its own CPU: KVM is open on kvm, and on no other",
    "boot": "emu reaches `sys.boot_completed`",
    "reboot": "`adb reboot` does too",
    "stop": "emu ends on SIGINT",
    "answers": "adb answers and emu runs on",
    "guest-reset": "no reset that nobody asked for",
    **{s: f"step: {s}" for s in STEPS},
    "webview": "step: webview, whose page works out the right answers",
    "frames": "that page gets its frames",
    "vulkan-order": "no page waits for good on the guest's Vulkan driver and gfxstream's order of commands, KVM's either",
    "native-crash": "no process ends by a fatal signal",
    "java-crash": "no app or service ends by an exception",
    "anr": "none that doesn't respond",
    "service-timeout": "no service misses its start's time, nor is killed for it (`bg anr`)",
    "network-stack": "system_server doesn't lose the network stack, which ends it (`Lost network stack`)",
    "bluetooth-hci": "Bluetooth's controller answers within its 2 s, and 5 s more, which nothing stretches",
    "bootanimation-mutex": "bootanimation doesn't abort on a destroyed mutex",
    "watchdog": "system_server's watchdog is quiet",
    "system-server": "system_server isn't started again",
    "kernel-fault": "no panic, BUG or oops",
    "kernel-warning": "no WARNING, stall, lockup or hung task",
    "tsc-unstable": "the kernel's watchdog doesn't call the TSC unstable",
    "kernel-trap": "no program without a handler gets a fatal signal",
    "emu-fault": "no guest fault and no panic in emu",
    "memory": "emu's memory beside the guest's RAM doesn't grow",
    "threads": "nor its threads",
    "held-files": "nor its open files",
}
ORDER = list(RULES)
# Known from other runs to be the image's own, whether or not this run's control shows it.
KNOWN = {"bootanimation-mutex": "QEMU has, in other runs"}
# Known by its stacks, and nobody's CPU. The renderer simee-2026.12.27 is to have ended it (#5259), so one page that hangs so
# fails, on KVM too: then the fix doesn't hold. Only the control without KVM, which is going away, is let off.
FIXED = ("vulkan-order",)
STRETCH = 10
# What a slow CPU alone can cause. That QEMU, as slow, has it too is named, and excuses nothing: only KVM does.
TIMED = ("anr", "service-timeout")
# As scripts/ci/x86-native-soak.sh allows. The translator's code cache, which fills, is a column of its own (code_mib).
SLACK = {"memory": ("other_mib", 64, " MiB"), "threads": ("threads", 8, ""), "held-files": ("files", 25, "")}
# A renderer and an allocator warm up for longer than that: in 20 minutes KVM's own memory grew by 78 MiB.
LEAST_NOTES, LEAST_SECONDS = 20, 3000


def is_control(arm):
    return re.split("[@+]", arm)[0] in ("kvm", "qemu")


def excuses(arm):
    """Whether what fails there is the image's own: not where the control is slowed more harshly than the translator is slow."""
    return arm in ("kvm", "qemu")


@dataclass
class Shard:
    name: str
    arm: str = "?"
    run: dict = field(default_factory=dict)
    steps: list = field(default_factory=list)
    samples: list = field(default_factory=list)
    events: list = field(default_factory=list)
    notes: list = field(default_factory=list)
    replaced: int = 0
    signs: Counter = field(default_factory=Counter)
    ended: int = 0
    collected: int = 0

    def bad(self, what, line):
        self.events.append(Event("complete", what, plain(line), line))


# What came with the three crashes that 36 Play had on the translator, counted with a crash and without.
SIGNS = {
    "a WebView surface that failed": re.compile(r"(?m)^.* chromium: .*eglCreatePbufferSurface failed with error EGL_\w+"),
    "an EGL that didn't start": re.compile(r"(?m)^.* libEGL *: eglInitialize\(\w+\) failed \(EGL_\w+\)"),
    "a collection that met 0x20002": re.compile(r"(?m)^.* F (?!DEBUG)\S+ *: .*GC tried to mark invalid reference 0x20002\b"),
}


def label(path):
    """`logs-host-1/soft`: a job has a directory for each arm. Older logs are an arm's alone."""
    return f"{path.parent.name}/{path.name}" if path.parent.name.startswith("logs-") else path.name


def shard(path):
    s = Shard(label(path))
    try:
        s.run = json.loads(read(path / "run.json"))
        s.arm = s.run["arm"]
        asked = s.run["asked"]
    except (OSError, ValueError, KeyError, TypeError) as e:
        s.bad("run.json", f"{label(path)}: no usable run.json: {type(e).__name__} {e}")
        return s
    began, ended = s.run.get("began") or 0, s.run.get("ended")
    if not ended:
        s.bad("end", f"{label(path)}: cut off: the script never wrote its end")
    # The soak keeps up to 150 s of its time to collect logs, and may not need them.
    elif "minutes" in asked and ended - began < 60 * asked["minutes"] - max(6 * asked["minutes"], 180):
        s.bad("much", f"{label(path)}: {(ended - began) / 60:.0f} of {asked['minutes']} minutes")
    if "boots" in asked and (s.run.get("boots") or 0) < asked["boots"]:
        s.bad("much", f"{label(path)}: {s.run.get('boots') or 0} of {asked['boots']} boots")
    if "tries" in asked and (s.run.get("rounds") or 0) < asked["tries"]:
        s.bad("much", f"{label(path)}: {s.run.get('rounds') or 0} of {asked['tries']} tries")
    if "minutes" in asked and not s.run.get("rounds") and "@" not in s.arm:
        s.bad("much", f"{label(path)}: not one round")
    try:
        for n, line in enumerate(read(path / "events.jsonl").splitlines(), 1):
            try:
                e = json.loads(line)
                s.steps.append({"t": 0, "boot": None, "took": None, "note": "", **e, "what": e["what"], "ok": e["ok"]})
            except (ValueError, KeyError, TypeError):
                s.bad("events.jsonl", f"{label(path)}: events.jsonl line {n} can't be read: {line[:80]}")
    except OSError:
        s.bad("events.jsonl", f"{label(path)}: no events.jsonl")
    for e in s.steps:
        rule = WHATS.get(e["what"])
        if rule is None:
            s.bad("events.jsonl", f"{label(path)}: an event this script doesn't know: {e['what']}")
        elif e["ok"] is False:
            note = str(e["note"] or "failed")
            s.events.append(Event(rule, e["what"], plain(note), note, f"{e['t']:.0f} s", e["boot"]))
    ordered(path, s)
    samples(path, s)
    logs(path, s)
    # The app that hangs so doesn't respond either.
    hung = [e for e in s.events if e.rule == "vulkan-order"]
    for e in s.events:
        if e.rule == "anr" and base(e.who) == APP and any(h.boot == e.boot and 0 <= e.at - h.at < 600 for h in hung):
            e.rule, e.line = "vulkan-order", f"{e.line}; after that page"
    for e in s.events:
        e.arm, e.shard = s.arm, label(path)
    return s


def ordered(path, s):
    """Takes the pages that the known deadlock stopped out of the steps that failed."""
    for step in [e for e in s.steps if e["what"] in ("webview", "press", "frames") and e["ok"] is False and e.get("asked")]:
        try:
            stacks = read(path / f"boot-{step['boot']}.stuck-{step['asked']}")
        except OSError:
            continue
        if vulkan_order(stacks):
            step["ok"] = None
            s.events = [e for e in s.events if (e.who, e.boot, e.when) != (step["what"], step["boot"], f"{step['t']:.0f} s")]
            line = f"{step['note'] or 'no answer'}: one thread in vkQueueWaitIdle within a submit, another at the driver's lock"
            at = seconds(time.strftime("%m-%d %H:%M:%S", time.gmtime((s.run.get("began") or 0) + step["t"])))
            s.events.append(Event("vulkan-order", APP, "deadlock", line, f"{step['t']:.0f} s", step["boot"], at=at))


def samples(path, s):
    try:
        head, *rows = [line.split("\t") for line in read(path / "samples.tsv").splitlines()]
        s.samples = [{k: float(v) for k, v in zip(head, r, strict=True)} for r in rows]
        if missing := {"t", "boot", *(c for c, _, _ in SLACK.values())} - set(head):
            raise ValueError(f"no column {', '.join(sorted(missing))}")
    except (OSError, ValueError) as e:
        s.samples = []
        s.bad("samples.tsv", f"{label(path)}: samples.tsv can't be read: {e}")


def logs(path, s):
    crashes, waits = [], set()
    booted = {e["boot"] for e in s.steps if e["what"] == "boot" and e["ok"]}
    for boot in sorted({e["boot"] for e in s.steps if e["what"] == "boot" and e["boot"] is not None}):
        # What the soak kept of every part that emu rolled over, .001 the oldest; else emu's own last one, .1.
        kept = sorted(path.glob(f"boot-{boot}.logcat.[0-9][0-9][0-9]")) or [path / f"boot-{boot}.logcat.1"]
        parts = [p for p in (*kept, path / f"boot-{boot}.logcat") if p.is_file()]
        text = "\n".join(read(p) for p in parts)
        found, lost = logcat(text, boot)
        # Once each: a stream of logcat that begins anew says again what it had said.
        s.ended += len(set(re.findall(r"(?m)^.* lowmemorykiller: Kill '.*$", text)))
        s.collected += len(set(re.findall(r"(?m)^.* GC freed .*$", text)))
        for sign, said in SIGNS.items():
            # A process says why it aborts more than once.
            s.signs[sign] += len({m[0].split()[2] for m in said.finditer(text)})
        crashes += found
        # An app that was replaced in mid-run, but for the soak's own.
        s.replaced += len({m for m in re.findall(r"(?m)^(\S+ \S+) .* ActivityManager: Force stopping (\S+) .*: installPackageLI$", text) if m[1] != APP})
        if lost:
            s.notes.append(f"{label(path)}: the start of boot-{boot}.logcat was overwritten; only tombstones and the dropbox tell what crashed then")
        if boot in booted and not text.strip():
            s.bad("logcat", f"{label(path)}: boot {boot} completed, and has no logcat")
        try:
            found, resets = console(read(path / f"boot-{boot}.log"), boot)
        except OSError:
            s.bad("log", f"{label(path)}: no boot-{boot}.log")
            continue
        s.events += found
        asked = sum(e["what"] == "reboot" and e["boot"] == boot for e in s.steps)
        if resets > asked:
            line = f"the guest reset {resets} times, and was asked to {asked} times"
            s.events.append(Event("guest-reset", "guest", "reset", line, "", boot))
    for file in sorted(path.glob("boot-*.dropbox")):
        n = re.fullmatch(r"boot-(\d+)", file.stem)
        text = read(file)
        waits |= set(re.findall(r"(?m)^(\S+ \S+) system_server_pre_watchdog ", text))
        found, entries, said = dropbox(text, int(n[1]) if n else "-")
        crashes += found
        if said and not entries:
            s.bad("dropbox", f"{label(path)}: {file.name} says it has {said} entries, and none can be read")
    if waits:
        s.notes.append(f"{label(path)}: system_server was stuck for half its watchdog's time {len(waits)} times, and went on")
    for file in sorted((path / "tombstones").glob("*")) + sorted((path / "anr").glob("*")):
        n = re.match(r"(\d+)-", file.name)
        boot = int(n[1]) if n else "-"
        text = read(file)
        # Beside them are stack traces that something asked for (trace_00, temp_anr_1.txt): no verdict of Android's.
        if file.parent.name == "anr" and (not re.match(r"(\d+-)?anr_", file.name) or "Watchdog-Type: pre_watchdog" in text[:2000]):
            continue
        e = tombstone(text.splitlines(), boot=boot) if file.parent.name == "tombstones" else anr_file(text, boot, file.name)
        if e:
            crashes.append(e)
        elif file.suffix != ".pb":
            s.bad(file.parent.name, f"{label(path)}: {file.parent.name}/{file.name} can't be read")
    # Logcat has them at the same moment, and says whose they are; a later boot's dropbox still lists an earlier boot's.
    named = [e for e in crashes if e.who != NOBODY]
    crashes = named + [e for e in crashes if e.who == NOBODY and not any(k.rule == e.rule and abs(k.at - e.at) < 15 for k in named)]
    crashes = once(crashes)
    if s.run.get("planted") or any(e["what"] == "plant" for e in s.steps):
        # The app's crashes on purpose. Only the first of each is; that they are there shows that these logs tell of crashes.
        for rule, why in PLANTED:
            mine = next((e for e in crashes if (e.rule, base(e.who)) == (rule, APP) and why in e.why), None)
            if mine:
                crashes.remove(mine)
            elif s.run.get("planted"):
                s.bad("logs", f"{label(path)}: the {rule} made on purpose is in no log, so no other would be")
    s.events += crashes


def held(shards, column, unit):
    """(what the cell says, by how much it grew, None if there is too little to tell), over the longest run of one emu a shard.

    What is less than chance explains counts as no growth: a web page takes and gives back hundreds of MiB."""
    told = []
    for s in shards:
        # A boot alone takes an hour where every block is compared, and emu grows all through it.
        if not s.run.get("rounds"):
            continue
        count = Counter(r["boot"] for r in s.samples)
        rows = [r for r in s.samples if count and r["boot"] == count.most_common(1)[0][0]]
        if len(rows) < LEAST_NOTES or rows[-1]["t"] - rows[0]["t"] < LEAST_SECONDS:
            continue
        # The first tenth warms emu up; the median of the next three is compared with that of the last three.
        n = max(len(rows) // 10, 1)
        parts = [[r[column] for r in part] for part in (rows[n : 4 * n], rows[-3 * n :])]
        early, late = map(statistics.median, parts)
        # Of a median of so many: 1.25 times a mean's.
        chance = 2.6 * 1.25 * math.sqrt(sum(statistics.pvariance(p) / len(p) for p in parts))
        grew = late - early
        told.append((grew if grew > chance else min(grew, 0), f"{early:.0f} to {late:.0f}{unit}" + (f", within the {chance:.0f} of chance" if 0 < grew <= chance else "")))
    if not told:
        return "", None
    most, said = max(told)
    return said + (f", the most of {len(told)} jobs" if len(told) > 1 else ""), most


def uptime(s):
    return max((s.run.get("ended") or 0) - (s.run.get("began") or 0), 0) / 3600


def maker(s):
    return next((m for m in ("Intel", "AMD") if m.lower() in s.run.get("host_cpu", "").lower()), "")


def hosted(s):
    """What one arm did on one host: the arms are only as fast as the host each had."""
    asked = " ".join(f"{v} {k}" for k, v in (s.run.get("asked") or {}).items())

    def times(what):
        took = [e["took"] for e in s.steps if e["what"] == what and e["ok"] and e["took"] is not None]
        tried = sum(e["what"] == what and e["ok"] is not None for e in s.steps)
        return f"{len(took)} of {tried}" + (f": {statistics.median(took):.1f}" if took else "")

    bad = Counter(e.rule for e in s.events)
    facts = [s.name, s.run.get("host_cpu", "?"), asked, s.run.get("rounds", "?"), times("boot"), times("reboot")]
    # Runs from before the setting had it on.
    store = s.run.get("store", "on" if re.search(r"playstore|google-tv|signed", s.run.get("image", "")) else None)
    store = {"on": "on, as shipped", None: "none"}.get(store, store)
    facts += [f"x{s.run.get('timeouts') or '?'}", store + (f"; {s.replaced} updates" if s.replaced else ""), ", ".join(f"{n} {r}" for r, n in bad.items()) or "none"]
    return [cell(f) for f in facts]


def oftener(mine, theirs):
    """Whether a step fails more often than a control's failures explain: chance gives such a difference in under 1 of 100 runs."""
    (a, n), (b, m) = mine, theirs
    if not n or not m:
        return False
    ways = sum(math.comb(n, i) * math.comb(m, a + b - i) for i in range(a, min(n, a + b) + 1))
    return ways / math.comb(n + m, a + b) < 0.01


def hides(tried, seen_by=0.05):
    """The rate up to which failures can stay unseen in so many tries, with 95% certainty."""
    return 1 - seen_by ** (1 / tried)


def pressed(arms, of, events):
    """What the crashes of each arm are to be seen beside: how often Android had too little memory, and how much it collected."""
    rows, kills = [["arm", "hours", "ended for memory", "an hour", "collections logged", "an hour", "crashes, none on purpose", "a thousand ended"]], {}
    for a in arms:
        hours = sum(map(uptime, of[a]))
        if not hours:
            continue
        ended, collected = sum(s.ended for s in of[a]), sum(s.collected for s in of[a])
        crashes = sum(e.arm == a and e.rule in ("native-crash", "java-crash") for e in events)
        kills[a] = ended
        rows.append([cell(a), f"{hours:.1f}", ended, f"{ended / hours:.0f}", collected, f"{collected / hours:.0f}", crashes, f"{1000 * crashes / ended:.1f}" if ended else "?"])
    out = ["", "### How little memory there was", "", *table([[str(c) for c in r] for r in rows])]
    for a, n in kills.items():
        if not is_control(a) and n < kills.get("kvm", 0) / 2:
            out += ["", f"**{cell(a)} had {100 * n / kills['kvm']:.0f}% of the processes ended for memory that KVM had: as few crashes there say less, and as many more.**"]
    return out


def power(arms, tries, hours, boots):
    """How large a difference this run could have found: a pass says no more than that."""
    ours = [a for a in arms if not is_control(a) and a != "?"]
    rows = [["step", "arm", "failed, of tries", "what a failure there could have been", *(f"against {a}'s" for a in ("kvm", "qemu") if a in arms)]]
    for rule in STEPS:
        for arm in ours:
            failed, tried = tries(rule, arm)
            if not tried:
                continue
            row = [rule, cell(arm), f"{failed} of {tried}", f"up to {hides(tried):.0%} of tries, unseen" if not failed else "seen"]
            for control in ("kvm", "qemu"):
                if control in arms:
                    theirs = tries(rule, control)
                    least = next((n for n in range(1, tried + 1) if oftener((n, tried), theirs)), None)
                    if not theirs[1]:
                        said = "it has no try"
                    elif not theirs[0]:
                        said = f"none of {theirs[1]}: any failure fails"
                    else:
                        said = f"{theirs[0]} of {theirs[1]}: " + (f"fails from {least} of {tried}" if least else "**could not fail**")
                    row.append(said)
            rows.append(row)
    out = ["", "### How large a difference this run could have found", "", *table(rows)] if len(rows) > 1 else []
    for arm in ours:
        if hours.get(arm):
            most = 3 / hours[arm]
            out += ["", f"{cell(arm)}, {hours[arm]:.1f} hours and {boots[arm]} boots: a crash, ANR or kernel warning that isn't listed can still come {most:.1f} times an hour"
                    + (f", or in {hides(boots[arm]):.0%} of boots." if boots[arm] else ".")]
    return out


def page_ends(paths, shards):
    """Per arm, how the pages of `tries` ended, whether the renderer's fix stepped in, and whether they look alike in the end."""
    ends, shots = {}, []
    for path, s in zip(paths, shards, strict=True):
        of = ends.setdefault(s.arm, Counter())
        for e in (e for e in s.steps if "early" in e):
            # On virtio-gpu the renderer knows no process's name and gives its own thread's: then the page under test is meant.
            named = [APP in name or re.fullmatch(r"RenderThread-\d+", name) is not None for name in e["early"]]
            mine = any(named)
            of["others"] += len(named) - sum(named)
            if not (e["what"] == "frames" and e["ok"]):
                known = any(k.why == "deadlock" and k.when == f"{t['t']:.0f} s" for t in s.steps if t.get("asked") == e["asked"] for k in s.events)
                of["hung" if known else "hung otherwise"] += 1
                of["hung, warned"] += mine
                continue
            of["saved" if mine else "alone"] += 1
            if e.get("shot"):
                shots.append((s.arm, mine, path / e["shot"]))
    if not any(ends.values()):
        return []
    sums = {p: hashlib.sha256(p.read_bytes()).hexdigest() for _, _, p in shots if p.is_file()}
    usual = Counter(sums[p] for _, mine, p in shots if p in sums and not mine)
    like = next((p for p in sums if usual and sums[p] == usual.most_common(1)[0][0]), None)
    spec = importlib.util.spec_from_file_location("png_drawn", Path(__file__).with_name("png-drawn.py"))
    png = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(png)
    # Each different picture once: unpacking one takes seconds.
    apart = {}

    def pictures(arm, saved):
        those = [p for a, mine, p in shots if (a, mine) == (arm, saved) and p in sums]
        if not those or like is None:
            return "none"
        for p in those:
            if sums[p] not in apart:
                try:
                    apart[sums[p]] = 0.0 if sums[p] == sums[like] else png.differing(like.read_bytes(), p.read_bytes())
                except Exception as e:  # Whatever a broken picture does to the reader.
                    print(f"{p}: {type(e).__name__}: {e}", file=sys.stderr)
                    apart[sums[p]] = 1.0
        same, most = sum(sums[p] == sums[like] for p in those), max(apart[sums[p]] for p in those)
        return f"{same} of {len(those)} the same" + (f", the others by up to {100 * most:.2f}% of pixels" if same < len(those) else "")

    head = ["arm", "hung: the known deadlock", "hung otherwise", "hung after the fix's warning", "finished with its warning", "finished without", "pictures of those with", "pictures of those without", "warnings about other processes"]
    rows = [head]
    for arm, n in ends.items():
        if n:
            rows.append([cell(arm), *(str(n[k]) for k in ("hung", "hung otherwise", "hung, warned", "saved", "alone")), pictures(arm, True), pictures(arm, False), str(n["others"])])
    return ["", "### How the pages ended", "", *table(rows), "", f"Pictures are compared with the most frequent one of the pages that finished on their own ({like.parent.name}/{like.name})." if like else "No pictures."]


def soak(paths, runs):
    shards = [shard(p) for p in paths]
    missing = []
    for name in [r["name"] for r in runs]:
        if not any(s.name in (name, f"logs-{name}") for s in shards):
            missing.append(Event("complete", "job", f"{plain(name)} left nothing", f"the job {name} left no logs"))
            missing[-1].arm, missing[-1].shard = next(r["arm"] for r in runs if r["name"] == name), name
    arms = sorted({s.arm for s in shards} | {e.arm for e in missing}, key=lambda a: (is_control(a), a))
    planned = {r["arm"] for r in runs}
    for wanted, there in (("the translator", any(not is_control(a) and a != "?" for a in arms)), ("KVM", any(map(excuses, arms)))):
        if not there and not planned:
            missing.append(Event("complete", "arm", f"no {wanted}", f"no logs of {wanted}", arm="?"))
    arms += ["?"] if "?" not in arms and any(e.arm == "?" for e in missing) else []
    events = [e for s in shards for e in s.events] + missing
    of = {a: [s for s in shards if s.arm == a] for a in arms}
    cells, unsure = {}, []

    for rule, (column, slack, unit) in SLACK.items():
        # The control first: what it grows by, the translator may too.
        for arm in sorted(arms, key=lambda a: not excuses(a)):
            said, grew = held(of[arm], column, unit)
            if grew is None:
                cells[rule, arm] = "too short to tell"
                unsure.append(f"{rule} on {arm}")
            else:
                cells[rule, arm] = said
                if grew > slack:
                    events.append(Event(rule, "emu", "grew", f"{said}, and {slack:.0f}{unit} are allowed", arm=arm, shard=arm))
                if excuses(arm):
                    slack = max(slack, SLACK[rule][1] + grew)

    control = [e for e in events if is_control(e.arm)]

    def twins(e):
        return [k for k in control if same(e, k) and e.rule not in SLACK]

    def tries(rule, arm):
        """(failed, tried) of a step. What is no step has no number of tries."""
        oks = [e["ok"] for s in of.get(arm, ()) for e in s.steps if rule in STEPS and WHATS.get(e["what"]) == rule and e["ok"] is not None]
        return oks.count(False), len(oks)

    def fails(e):
        if e.rule in FIXED:
            return not e.arm.startswith("qemu")
        if e.rule in ("complete", "cpu") or is_control(e.arm):
            return e.rule in ("complete", "cpu")
        if e.rule == "answers":
            # A device lost for minutes: how often a control loses one is nowhere counted, so it excuses none.
            return True
        same_too = {k.arm for k in twins(e) if excuses(k.arm) and (k.arm == "kvm" or e.rule not in TIMED)}
        return e.rule not in KNOWN and all(oftener(tries(e.rule, e.arm), tries(e.rule, a)) for a in same_too)

    def among(rule, arm):
        return f" ({tries(rule, arm)[0]} of {tries(rule, arm)[1]})" if tries(rule, arm)[1] else ""

    rows, never = [["rule", *(cell(a) for a in arms)]], set()
    for rule in ORDER:
        row = [f"**{rule}**: {RULES[rule]}"]
        for arm in arms:
            mine = [e for e in events if (e.rule, e.arm) == (rule, arm)]
            steps = [e for s in of[arm] for e in s.steps if WHATS.get(e["what"]) == rule]
            tried = [e for e in steps if e["ok"] is not None and rule != "complete"]
            said = cells.get((rule, arm), "")
            if tried:
                good = [e["took"] for e in tried if e["ok"] and e["took"] is not None]
                said = f"{sum(e['ok'] for e in tried)} of {len(tried)}" + (f", median {statistics.median(good):.1f} s" if good else "")
            elif rule in WHATS.values() and rule not in ("answers", "complete") and not mine:
                note = next((str(e["note"]) for e in steps), "")
                said = f"can't: {cell(note, 60)}" if note else "not tried"
                others = any(e["ok"] is not None for a in arms if a != arm for s in of[a] for e in s.steps if WHATS.get(e["what"]) == rule)
                if others:
                    unsure.append(f"{rule} on {arm}")
            elif rule == "complete":
                whole = [s for s in of[arm] if not any(e.shard == s.name for e in mine)]
                said = f"{len(whole)} of {len(of[arm]) + sum(e.who == 'job' for e in mine)}"
            elif not said:
                said = str(len(mine))
            theirs = [e["ok"] for a in arms if is_control(a) for s in of[a] for e in s.steps if WHATS.get(e["what"]) == rule]
            if tried and rule not in never and rule != "answers" and not any(theirs):
                # Then the step may be what is wrong: that proves nothing about anyone's CPU.
                if False in theirs:
                    never.add(rule)
                    unsure.append(f"{rule}, which never worked on the control")
            if any(map(fails, mine)):
                said += " **FAIL**"
            elif mine and not is_control(arm):
                said += ", the image's own"
            elif not mine and said not in ("too short to tell", "not tried") and not said.startswith("can't"):
                said += " ok"
            row.append(said)
        rows.append(row)

    failed = [e for e in events if fails(e)]
    first = next((s.run for s in shards if s.run), {})
    out = [f"## Android's soak on simee's own CPU: {'FAIL' if failed else 'pass'}", ""]
    # What a slower control excuses, KVM's rate doesn't.
    for rule in STEPS:
        for arm in arms:
            (a, n), (b, m) = tries(rule, arm), tries(rule, "kvm")
            if not is_control(arm) and n and m and a / n > b / m:
                sure = "more than chance explains" if oftener((a, n), (b, m)) else "chance could do that"
                slow = f", QEMU {tries(rule, 'qemu')[0]} of {tries(rule, 'qemu')[1]}" if tries(rule, "qemu")[1] else ""
                out += [f"**{rule} fails more often on {cell(arm)} than on KVM**: {a} of {n}, KVM {b} of {m}{slow}; {sure}.", ""]
    shape = f"{first.get('image', '?')}, {first.get('cores', '?')} vCPU, {first.get('memory', '?')} MiB"
    out += [f"{cell(shape)}, emu at {code(first.get('emu', '?'), 80)}", ""]
    out += table([["job", "host", "asked", "rounds", "boots: median, s", "reboots: median, s", "timeouts", "Play Store", "failures"], *map(hosted, shards)])
    makers = {m for s in shards if (m := maker(s))}
    if len(makers) == 1:
        out += ["", f"All of it on {makers.pop()}'s CPUs: nothing is known of another maker's."]
    out.append("")
    out += table(rows)
    if short := [s.name for s in shards if (s.run.get("timeouts") or STRETCH) < STRETCH and not is_control(s.arm)]:
        out += ["", f"Without Android's timeouts stretched {STRETCH} times, any slow guest has ANRs and service timeouts: {cell(', '.join(short))}."]
    if [s for s in shards if s.arm == "kvm" and s.run.get("timeouts") == 1]:
        out += ["", f"KVM ran without Android's timeouts stretched: emu asks for that only where its CPU is slow. An ANR there is one of {STRETCH} times less patience."]
    out += page_ends(paths, shards)
    if any(e.rule in FIXED for e in events):
        rates = []
        for arm in arms:
            pages = sum(e["what"] == "webview" for s in of[arm] for e in s.steps)
            hung = sum(e.arm == arm and e.why == "deadlock" for e in events)
            rates += [f"{cell(arm)} {hung} of {pages} pages"] if pages else []
        out += ["", f"The deadlock of the guest's Vulkan driver with gfxstream's order of commands, known by its stacks, which the renderer is to have ended: {', '.join(rates)}."]
    signs = [f"{sign}: " + ", ".join(f"{cell(a)} {sum(s.signs[sign] for s in of[a])}" for a in arms if of[a]) for sign in SIGNS]
    out += ["", f"In logcat, with a crash or without: {'; '.join(signs)}."]
    if any(s.ended or s.run.get("pressure") for s in shards):
        out += pressed(arms, of, events)
    out += power(arms, tries, {a: sum(map(uptime, of[a])) for a in arms}, {a: sum(e["what"] in ("boot", "reboot") and bool(e["ok"]) for s in of[a] for e in s.steps) for a in arms})
    if unsure:
        out += ["", f"Neither passed nor failed, for want of something to go by: {cell(', '.join(unsure))}."]
    # Each once, the translator's own first.
    groups = []
    for e in sorted(events, key=lambda e: (not fails(e), is_control(e.arm), ORDER.index(e.rule))):
        for g in groups:
            if g[0].arm == e.arm and same(g[0], e):
                g.append(e)
                break
        else:
            groups.append([e])
    if groups:
        rows = [["", "rule", "arm", "times", "first: job, boot, time", "what the log says", "the control has it too"]]
        for g in groups:
            e, on = g[0], Counter(k.arm for k in twins(g[0]))
            too = "" if is_control(e.arm) or e.rule == "complete" else ", ".join(f"{cell(a)} x{n}{among(e.rule, a)}" for a, n in on.items()) or "no"
            if too == "no" and e.rule in KNOWN:
                too = f"no; {KNOWN[e.rule]}"
            if too == "no" and (others := sorted({base(k.who) for k in control if (k.rule, k.why) == (e.rule, e.why)})):
                too = f"no, but for the same reason in {cell(', '.join(others))}"
            where = " ".join(str(x) for x in (e.shard, "" if e.boot in ("-", None) else f"boot {e.boot}", e.when) if x)
            rows.append(["**FAIL**" if fails(e) else "seen", e.rule, cell(e.arm), f"{len(g)}{among(e.rule, e.arm)}", cell(where), code(e.line), too])
        out += ["", "### What went wrong", "", *table(rows)]
    if notes := [n for s in shards for n in s.notes]:
        out += ["", *(f"- {cell(n)}" for n in notes[:20])]
    return out, bool(failed)


# --- One boot of each image -------------------------------------------------------------------------------------------

# emu turns these down itself, before there is a CPU (#2239, #2270).
REFUSED = "this image draws with the host's GL"
FAR = [
    ("Android drew its boot animation", r"starting service 'bootanim'"),
    ("system_server ran", r"Entered the Android system server!"),
    ("zygote ran", r"starting service 'zygote'"),
    ("Android's init ran", r"init: init second stage started"),
    ("the first init ran", r"init: init first stage started"),
    ("the kernel ran", r"Linux version"),
]


def image_logs(folder):
    """(what failed in one boot, how far it got, whether there is a logcat: images without a debuggable build give none)"""
    found, whole = [], ""
    for name in ("logcat.1", "logcat.1.gz", "logcat", "logcat.gz"):
        if (folder / name).is_file():
            whole += read(folder / name)
    crashed, there = logcat(whole)[0], bool(whole.strip())
    for name in ("dropbox", "dropbox.gz"):
        if (folder / name).is_file():
            crashed += dropbox(read(folder / name))[0]
    for name in ("log", "log.gz"):
        if (folder / name).is_file():
            text = read(folder / name)
            found += console(text)[0]
            whole += text
    return found + once(crashed), next((what for what, line in FAR if re.search(line, whole)), "nothing ran"), there


def images(paths, runs):
    boots, broken = {}, []
    for path in paths:
        try:
            head, *rows = [line.split("\t") for line in read(path / "boots.tsv").splitlines()]
            head = [h.lower().replace(" ", "_") for h in head]
            for r in rows:
                row = dict(zip(head, r))
                row["events"], row["far"], row["logcat"] = image_logs(path / f"{row['image'].replace(':', '-')}-{row['shape']}" / row["board"])
                if not row["boot_ms"].isdigit() and row["boot_ms"] != "-":
                    raise ValueError(f"boot ms {row['boot_ms']!r}")
                boots.setdefault((row["image"], row["shape"]), {})[row["board"]] = row
            if not rows:
                broken.append(f"{path.name}: boots.tsv has no boot")
        except (OSError, ValueError, KeyError) as e:
            broken.append(f"{path.name}: boots.tsv can't be read: {type(e).__name__} {e}")
    for run in runs:
        for image in run["images"]:
            if not any(i == image for i, _ in boots):
                broken.append(f"{image}: the job {run['name']} left no boot of it")
    slow = sorted({b for row in boots.values() for b in row} - {"native", "qemu"}) or ["soft"]
    head = ["image", "shape", "arm", "KVM boot, s", "translator boot, s", "drawn: KVM, translator"]
    rows = [[*head, "crashes only on the translator", "verdict", "first failure"]]
    failed = 0

    def time(row):
        return "-" if not row else f"{int(row['boot_ms']) / 1000:.0f}" if row["boot_ms"] != "-" else "never"

    for (image, shape), row in boots.items():
        kvm = row.get("native")
        control = [e for b in ("native", "qemu") for e in (row.get(b) or {}).get("events", [])]
        for arm in slow:
            mine, only, first = row.get(arm), [], ""
            if mine:
                only = [e for e in mine["events"] if not any(same(e, k) for k in control)]
                note = mine.get("note", "")
                if mine["boot_ms"] == "-":
                    # The script says how far it came, but for the oldest logs.
                    first = note if "; reached " in note else f"{note or 'no boot'}; {mine['far']}"
            # The earliest: what comes after a crash is often its doing.
            blamed = [e for e in only if e.rule not in KNOWN]
            if only:
                e = (blamed or only)[0]
                first = f"{e.rule}: {e.line}" + (f"; {first}" if first else "")
            refused = [REFUSED in (r or {}).get("note", "") for r in (kvm, mine)]
            if not mine:
                verdict, first = "**FAIL**", first or f"not booted on {arm}"
            elif refused[1] and (refused[0] or not kvm):
                verdict, first = "not supported", REFUSED
            elif mine["boot_ms"] == "-" and kvm and kvm["boot_ms"] == "-":
                verdict = "the image's own"
            elif mine["boot_ms"] == "-" or blamed:
                verdict = "**FAIL**"
            elif mine.get("drawn") != "yes" and (not kvm or kvm.get("drawn") == "yes"):
                verdict, first = "**FAIL**", "booted and drew nothing"
            else:
                verdict = "ok" if kvm else "ok, without KVM's"
            failed += verdict == "**FAIL**"
            if mine and mine["boot_ms"] != "-" and not mine["logcat"]:
                crashes = "unknown: no logcat"
            else:
                crashes = ", ".join(f"{n} x {cell(k, 80)}" for k, n in Counter(f"{base(e.who)} ({e.rule})" for e in only).items())
            drawn = f"{(kvm or {}).get('drawn', '-')}, {(mine or {}).get('drawn', '-')}"
            rows.append([cell(image), cell(shape), cell(arm), time(kvm), time(mine), cell(drawn), crashes or "none", verdict, code(first)])
    good = Counter(r[-2] for r in rows[1:])
    out = [f"## Android's images on simee's own CPU: {'FAIL' if failed or broken else 'pass'}", ""]
    out += [", ".join(f"{n} {k.strip('*')}" for k, n in good.items()), "", *table(rows)]
    if broken:
        out += ["", "### Missing or unreadable", "", *(f"- {cell(b, 200)}" for b in broken)]
    return out, bool(failed or broken)


def image_of(path):
    try:
        return str(json.loads(read(path / "run.json"))["image"])
    except (OSError, ValueError, KeyError, TypeError):
        return None


def soaks(paths, runs):
    """A verdict for each image: a crash that KVM has on one of them excuses none on another."""
    idle = [p for p in paths if (p / "not-started").is_file()]
    paths = [p for p in paths if p not in idle]
    runs = [r for r in runs if not any(p.name == f"logs-{r['name'].partition('/')[0]}" for p in idle)]
    # Logs that don't tell their image go with the one that the plan gave their job.
    planned = {f"logs-{r['name']}": r["image"] for r in runs if r.get("image")}
    of = {p: image_of(p) or planned.get(label(p)) or planned.get(p.name) for p in paths}
    names = sorted({i for i in of.values() if i} | {r["image"] for r in runs if r.get("image")})
    lost = [p for p, i in of.items() if not i]
    out, failed = [], False
    for n, image in enumerate(names or [None]):
        mine = [p for p in paths if of[p] == image or n == 0 and p in lost]
        said, bad = soak(mine, [r for r in runs if (r.get("image") or image) == image])
        out += [*([""] if out else []), *said]
        failed |= bad
    if idle:
        out += ["", f"{len(idle)} jobs never started, since others had failed: {cell(', '.join(sorted(p.name for p in idle)), 300)}."]
    return out, failed


def nested(path):
    return not (path / "run.json").exists() and any(path.glob("*/run.json"))


def main(args):
    runs = []
    if args[1:2] == ["--runs"] and len(args) > 2:
        try:
            runs = json.loads(args[2])
            if args[0] == "soak":
                runs = [{"name": f"{r['name']}/{p['arm'].replace('@', '-')}" + (f".{p['turn']}" if p.get("turn", 1) > 1 else ""), "arm": p["arm"], "image": r.get("image")} for r in runs for p in r["parts"]]
            assert all(r["name"] and (r.get("arm") or r["images"]) for r in runs)
        except (ValueError, KeyError, TypeError, AssertionError):
            print("--runs: not the plan's jobs", file=sys.stderr)
            return 2
        del args[1:3]
    if len(args) < 2 or args[0] not in ("soak", "images"):
        print(__doc__, file=sys.stderr)
        return 2
    paths = [Path(a) for a in args[1:]]
    if not any(p.is_dir() and any(p.iterdir()) for p in paths):
        print(f"nothing to read in {' '.join(args[1:])}", file=sys.stderr)
        return 2
    if args[0] == "soak":
        # A job's directory has one for each arm.
        paths = [q for p in paths for q in (sorted(c for c in p.iterdir() if c.is_dir()) if p.is_dir() and nested(p) else [p])]
    out, failed = (soaks if args[0] == "soak" else images)(paths, runs)
    print("\n".join(out))
    return int(failed)


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
