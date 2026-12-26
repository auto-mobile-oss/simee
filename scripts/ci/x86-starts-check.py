#!/usr/bin/env python3
"""Is it our CPU that has Android's graphics fail to start, or a race in the guest that any CPU shows?

  x86-starts-check.py <dir>...     directories of `x86-soak.py --starts`, of every arm, from every machine

The question. On 36:google_apis_playstore, 2 of 1,020 starts of ANGLE failed on simee's own x86-64 CPU and none of 1,407 on KVM; one of the
two took Maps down (#4841). The likely cause, read in the sources first: Mesa's gfxstream driver fills its list of the host's
Vulkan extensions once a process and without a lock. A thread that starts Vulkan while another one fills the list gets a short one, or
none with VK_KHR_swapchain, without which eglInitialize fails and HWUI aborts.

What is counted: processes, each new. Nine of twelve have two threads that are let go at the same moment or a little apart, and
three have one, the control. A thread begins with Vulkan, with EGL or with a picture by HWUI. In the end every thread makes an instance, lists its devices, asks for the first one's extensions with both calls, and
starts EGL. Four things are counted, each by itself:

  LIST      somebody in the process was told a short list: a thread of the test itself (fewer extensions than usual, none by the name
            VK_KHR_swapchain, or VK_INCOMPLETE), ANGLE (it offers fewer extensions of its own than usual) or HWUI (it aborts for want of a
            swapchain, or can't draw to its surface). EGL and CRASH are part of it
  EGL       eglInitialize fails, or the instance or its devices do
  CRASH     the process dies, and its last words are of one of these: what took Maps down
  ELSE      another crash, no answer, another EGL call that fails, a wrong string or pixel

Processes that Android ended for memory, and starts for which it gave no process, count for nothing, and so does a boot on which one of
the six failures on purpose wasn't found.

THE RULE, fixed on 2026-12-26 before the first run on x86-64, for each of the four. (By then the test had been
tried out on an arm64 device of the same Android build, on an Apple CPU with neither KVM nor our translator: LIST in 38 of 1,125 processes with
two threads and in none of 375 with one, one CRASH, no EGL. That is no arm here.) Both arms run on the same hosts, in turns. Counts are of processes with two
threads, unless it says one.

  Size      20,000 on the translator and at least as many on KVM, with one-thread processes at a third of that beside them. An arm may stop
            after a boot at which it has 10 of EGL.
  RACE      KVM shows it too: it is a race in the guest and not our CPU, and only the rates are left to compare. One is enough.
  OURS      The translator shows it and KVM doesn't, and KVM has run long enough: if both had the same rate, the chance that all of them
            fall on the translator, (its share of all processes) ^ (their number), is under 1%. Ours to explain, which isn't yet our fault:
            a race can also need a slow CPU. KVM alone is run on until this or RACE is reached, or 200,000.
  ABSENT    Nobody shows it in 20,000 each. For EGL, this run then doesn't bring what the soak saw: the translator's rate here is under
            0.015%, and the soak's was 0.024% at the least (both 95%). It says nothing of the cause.
  OPEN      Everything else, with what is missing.
  Control   LIST or EGL in a process with one thread, on any arm, refutes this race as the only cause: it is said beside the verdict. That
            one thread is safe is said only if the chance to see none at the two-thread rate is under 1%.

A third arm compares each block of code with the interpreter the first few times it runs (EMU_X86_CHECK). It is slow, so its counts are told but
decide nothing. A difference that it finds is a fault of the translator, whatever the counts say.

Exit code: 0 if all are RACE or ABSENT, 1 with an OURS or a difference, 3 with an OPEN, 2 if there was nothing to read.
"""

import gzip
import json
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

# start.c's `enum Field`.
FIELDS = "instance devices counted count filled got swapchain egl egl_error egl_step vulkan_began vulkan_ended egl_began egl_ended vulkan_sum egl_sum egl_length".split()
STEPS = {1: "eglGetDisplay", 2: "eglInitialize", 3: "eglChooseConfig", 4: "eglCreatePbufferSurface", 5: "eglCreateContext", 6: "eglMakeCurrent"}
VK_INCOMPLETE, SIZE, STOP, MOST, SURE = 5, 20_000, 10, 200_000, 0.01
PLANTED = 900_001
KINDS = ("LIST", "EGL", "CRASH", "ELSE")
LAST_WORDS = re.compile(r"eglInitialize\(.*failed|Extension not supported|VK_ERROR_EXTENSION_NOT_PRESENT|hasKHRSwapchainExtension")
UNDRAWN = re.compile(r"WrapAndroidHardwareBuffer failed|called with an invalid surface")


def lines(path):
    with (gzip.open if path.suffix == ".gz" else open)(path, "rt", errors="replace") as f:
        yield from f


def threads(start):
    return [dict(zip(FIELDS, t)) for t in start["threads"]]


def began(thread):
    return min((t for t in (thread["vulkan_began"], thread["egl_began"]) if t > 0), default=0)


def signs(thread, usual):
    """What this thread saw of the race, and what else was wrong with it."""
    race, other = [], []
    if thread["instance"]:
        race.append(f"vkCreateInstance failed ({thread['instance']})")
    elif thread["devices"]:
        race.append(f"vkEnumeratePhysicalDevices failed ({thread['devices']})")
    else:
        if VK_INCOMPLETE in (thread["counted"], thread["filled"]):
            race.append("VK_INCOMPLETE")
        elif thread["counted"] or thread["filled"]:
            race.append(f"vkEnumerateDeviceExtensionProperties failed ({thread['counted'] or thread['filled']})")
        if not thread["swapchain"]:
            race.append("no VK_KHR_swapchain")
        if usual["got"] and thread["got"] < usual["got"]:
            race.append("a short list of extensions")
        elif not race and usual["vulkan_sum"] and thread["vulkan_sum"] != usual["vulkan_sum"]:
            other.append("Vulkan told something else")
    if not thread["egl"]:
        what = f"{STEPS.get(thread['egl_step'], '?')} failed (0x{thread['egl_error']:x})"
        (race if thread["egl_step"] <= 2 else other).append(what)
    elif thread["egl_length"] < usual["egl_length"]:
        race.append("ANGLE offers fewer extensions")
    elif usual["egl_sum"] and thread["egl_sum"] != usual["egl_sum"]:
        other.append("EGL told something else, or drew it")
    return race, other


def kinds(race, other):
    """Which of KINDS it has."""
    egl = any(re.match("eglInit|eglGetD|vkCreateI|vkEnumerateP", one) for one in race)
    return [k for k, has in zip(KINDS, (race, egl, any(one.startswith("it died") for one in race), other)) if has]


class Boot:
    """What one directory has."""

    def __init__(self, path):
        self.path, self.run = path, json.loads((path / "run.json").read_text())
        self.arm = self.run["arm"].partition("+")[0]
        file = path / "starts.jsonl"
        every = [json.loads(line) for line in file.read_text().splitlines() if line.endswith("}")] if file.exists() else []
        self.planted = [s for s in every if s["n"] >= PLANTED]
        self.starts = [s for s in every if s["n"] < PLANTED]
        # What most were told is right: the first one may have been the wrong one.
        self.usual = {}
        for field in ("got", "vulkan_sum", "egl_sum", "egl_length"):
            count = Counter(t[field] for s in self.starts for t in threads(s) if t[field] > 0)
            self.usual[field] = count.most_common(1)[0][0] if count else 0
        self.words = self.last_words()
        self.mismatches = [line.strip()[:200] for log in sorted([*path.glob("boot-*.log"), *path.glob("boot-*.log.gz")]) for line in lines(log) if "panicked at" in line]

    def last_words(self):
        """Of the processes that died, whether they told of a failed start before."""
        died = {(str(s["boot"]), str(s["pid"])) for s in self.starts if s["how"] in ("died", "silent") or s.get("note")}
        found = {}
        for log in self.path.glob("boot-*.logcat*") if died else []:
            boot = log.name.split(".")[0].removeprefix("boot-")
            for line in lines(log):
                if (LAST_WORDS.search(line) or UNDRAWN.search(line)) and (key := (boot, (line.split(None, 3) + [""] * 3)[2])) in died:
                    found.setdefault(key, line.strip()[:200])
        return found

    def judged(self, start):
        """(LIST and EGL, ELSE, the thread that has it: "first", "second" or ""), or None for one that doesn't count."""
        note = start.get("note", "")
        if start["how"] == "unbound":
            return None
        if start["how"] == "died":
            if re.search(r"reason=(3|10|13|14) |reason=2 status=9 ", note):
                return None
            if words := self.words.get((str(start["boot"]), str(start["pid"]))):
                failed = "HWUI had no swapchain" if "hasKHR" in words else "HWUI's surface was invalid" if UNDRAWN.search(words) else "a failed start of EGL"
                return [f"it died after {failed}"], [], ""
            what = {"5": "a native crash", "4": "a Java exception", "6": "an ANR"}
            m = re.search(r"reason=(\d+)", note)
            return [], [f"it died: {what.get(m[1], 'reason ' + m[1]) if m else 'unknown'}"], ""
        if start["how"] == "silent":
            return [], ["no answer"], ""
        race, other, who = [], [note.split(";")[0][:80]] if note else [], ""
        if "HWUI" in note and (str(start["boot"]), str(start["pid"])) in self.words:
            race, other = ["HWUI's surface is invalid"], []
        its = threads(start)
        order = sorted(range(len(its)), key=lambda i: began(its[i]))
        for place, i in enumerate(order):
            r, o = signs(its[i], self.usual)
            if (r or o) and len(its) > 1:
                who += ("first" if place == 0 else "second") + " "
            race += r
            other += o
        return race, other, " and ".join(who.split())

    def plants_found(self):
        """Which of the failures on purpose weren't seen for what they are."""
        if not self.planted:
            return ["none was made"]
        by, missing = {s["n"] - PLANTED: s for s in self.planted}, []
        wanted = ["a short list of extensions", "no VK_KHR_swapchain", "eglCreatePbufferSurface failed", "EGL told something else", "a native crash", "no answer"]
        for i, what in enumerate(wanted):
            race, other, _ = (self.judged(by[i]) if i in by else None) or ([], [], "")
            if not any(what in one for one in race + other):
                missing.append(what)
        return missing


def chance(ours, of_ours, of_kvm):
    """That all of them fall on the translator, if both arms had the same rate."""
    return (of_ours / (of_ours + of_kvm)) ** ours if ours else 1.0


def verdict(what, soft, kvm):
    """`soft` and `kvm` are (with it, of so many)."""
    (x, n), (y, m) = soft, kvm
    rates = f"{x} of {n:,} on the translator, {y} of {m:,} on KVM"
    if y:
        return "RACE", f"{what}: KVM shows it too, so it isn't our CPU: {rates}."
    if x:
        if (p := chance(x, n, m)) < SURE:
            return "OURS", f"{what}: only the translator shows it ({rates}; {p:.1%} if both had the same rate). Ours to explain."
        need = int(n * (SURE ** (-1 / x) - 1)) + 1
        return "OPEN", f"{what}: {rates}. That can be chance ({p:.0%}): KVM needs {need:,}{', more than it is run for' if need > MOST else ''}."
    if n >= SIZE and m >= SIZE:
        return "ABSENT", f"{what}: nobody shows it ({rates}). This run doesn't bring it, and says nothing of a cause."
    return "OPEN", f"{what}: nobody shows it yet ({rates}); {SIZE:,} each are needed."


def report(paths):
    boots, bad, out = [], [], ["## Starts of the graphics", ""]
    for path in paths:
        try:
            boots.append(Boot(path))
        except (OSError, ValueError, KeyError) as e:
            bad.append(f"{path}: {type(e).__name__}: {e}")
    if not boots:
        return 2, "\n".join(["nothing to read", *bad])
    count, others, where, listed = defaultdict(Counter), defaultdict(Counter), defaultdict(Counter), []
    for boot in boots:
        c = count[boot.arm]
        if missing := boot.plants_found():
            bad.append(f"{boot.path} doesn't count ({len(boot.starts)} starts): not found of what went wrong on purpose: {', '.join(missing)}")
            continue
        c["boots"] += 1
        for start in boot.starts:
            judged = boot.judged(start)
            many = "two" if len(start["kind"]) == 2 else "one"
            if judged is None:
                c["not counted"] += 1
                continue
            race, other, who = judged
            c[many] += 1
            for kind in kinds(race, other):
                c[f"{many} {kind}"] += 1
            for one in set(race + other):
                others[boot.arm][f"{many} thread{'s' * (many == 'two')}: {one}"] += 1
            if race:
                where[boot.arm][f"{start['kind']}, {who or 'process'}"] += 1
            if race or other:
                listed.append(f"| {boot.arm} | {boot.path.name} | {start['n']} | {start['kind']} {start['gap']} | {who} | {'; '.join(dict.fromkeys(race + other))[:160]} | {start.get('pid', '')} |")
    arms = sorted(count, key=lambda a: ("soft", "kvm").index(a) if a in ("soft", "kvm") else 2)
    out += ["| Arm | boots | two threads | LIST | EGL | CRASH | ELSE | one thread | LIST | EGL | CRASH | ELSE | not counted |", "|" + "---|" * 13]
    for arm in arms:
        c = count[arm]
        cells = [c["boots"]] + [f"{c[k]:,}" for many in ("two", "one") for k in (many, *(f"{many} {kind}" for kind in KINDS))]
        out.append(f"| {arm} | " + " | ".join(map(str, [*cells, f"{c['not counted']:,}"])) + " |")
    out.append("")
    for arm in arms:
        if others[arm]:
            out.append(f"- {arm}: " + "; ".join(f"{what} {n}×" for what, n in others[arm].most_common(20)))
        if where[arm]:
            out.append(f"- {arm}, the signs by kind and thread: " + "; ".join(f"{what} {n}×" for what, n in where[arm].most_common(20)))
    soft, kvm = count["soft"], count["kvm"]
    verdicts = []
    for arm in arms:
        if n := count[arm]["two LIST"]:
            out.append(f"- {arm}: of {n} with a short list, eglInitialize failed in {count[arm]['two EGL']} and {count[arm]['two CRASH']} crashed for it")
    for kind in KINDS:
        found, says = verdict(kind, *((c[f"two {kind}"], c["two"]) for c in (soft, kvm)))
        verdicts.append(found)
        out += ["", f"**{found}.** {says}"]
        if kind == "ELSE":
            continue
        for arm in arms:
            c = count[arm]
            if c[f"one {kind}"]:
                out.append(f"Control on {arm}: one thread sees it too ({c[f'one {kind}']} of {c['one']:,}): that race isn't the only cause.")
            elif c[f"two {kind}"]:
                none = (1 - c[f"two {kind}"] / c["two"]) ** c["one"]
                out.append(f"Control on {arm}: 0 of {c['one']:,} with one thread" + (": one thread is safe." if none < SURE else f", which is too few to say that one is safe ({none:.0%})."))
    mismatches = [f"{b.path} ({b.arm}): {m}" for b in boots for m in b.mismatches]
    if mismatches:
        out += ["", "**DIFFERENCE.** emu stopped by itself, which is how the check arm tells of a difference:", *(f"- {m}" for m in mismatches[:10])]
    if listed:
        out += ["", "| Arm | logs | start | kind, gap in µs | thread | what | pid |", "|---|---|---|---|---|---|---|", *listed[:40]]
        out += [f"and {len(listed) - 40} more"] if len(listed) > 40 else []
    out += ["", *(f"- **{b}**" for b in bad)] if bad else []
    versions = sorted({f"{b.arm}: {b.run.get('emu', '')[:60]}, {b.run['image']}, {b.run.get('host_cpu')}" for b in boots})
    out += ["", *(f"- {v}" for v in versions)]
    code = 1 if mismatches or "OURS" in verdicts else 3 if "OPEN" in verdicts else 0
    return code, "\n".join(out)


def has_enough(paths):
    """For the script that starts the boots: how many processes with two threads count, and how many of them have EGL."""
    two = egl = 0
    for path in paths:
        boot = Boot(path)
        if boot.plants_found():
            continue
        for start in boot.starts:
            if len(start["kind"]) == 2 and (judged := boot.judged(start)):
                two += 1
                egl += "EGL" in kinds(*judged[:2])
    return two, egl


if __name__ == "__main__":
    if sys.argv[1:2] == ["--count"]:
        print(*has_enough([p for p in map(Path, sys.argv[2:]) if (p / "run.json").exists()]))
    elif len(sys.argv) > 1 and not sys.argv[1].startswith("-"):
        code, text = report([Path(p) for p in sys.argv[1:]])
        print(text)
        sys.exit(code)
    else:
        sys.exit(__doc__)
