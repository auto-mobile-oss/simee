#!/usr/bin/env python3
"""What the vCPUs of simee's own arm64 CPU did between two lines of emu's log: the counts emu prints every 30 s,
the last before each line subtracted, summed over the vCPUs (#6235).

  python3 -I scripts/soft-arm-delta.py <android.log> <apps.txt> [<from phase> [<to phase>]]

The lines are the `PHASE-LINE <name> <line>` that scripts/soft-arm-apps.sh writes (from `settled` to `collect` by
default). Each end is up to 30 s early, so give phases of minutes.
"""
import re
import sys

KINDS = ("software CPU", "translator", "native user code")
LINE = re.compile(r"emu: (software CPU|translator|native user code): (vcpu\d+): (.*)")


def numbers(kind, text):
    """The counters of one report line, by name."""
    found = {}
    if kind == "software CPU":
        if text.startswith("Stats {"):
            return {name: float(n) for name, n in re.findall(r"(\w+): (\d+)", text)}
        m = re.match(r"(\d+) instructions in ([\d.]+) s \(([\d.]+) s idle\).*?(\d+) interrupts, (\d+) shootdowns \(([\d.]+) s\)", text)
        if m:
            names = ("instructions", "seconds", "idle_s", "interrupts", "shootdowns", "shootdown_s")
            return dict(zip(names, map(float, m.groups())))
    elif kind == "translator":
        section = "interpreted"
        for part in text.split("; "):
            if part.startswith("registers "):
                section, part = "register", part[len("registers "):]
            elif part.startswith("tlb flushes: "):
                section, part = "tlb_flush", part[len("tlb flushes: "):]
            elif part.startswith("code flushes: "):
                section, part = "code_flush", part[len("code flushes: "):]
            elif part.startswith("making blocks "):
                found["making_blocks_s"] = float(part.split()[2])
                continue
            elif part.startswith(("unfilled misses=", "untranslated-state=")):
                section = ""
            for name, n in re.findall(r"([\w:-]+(?: misses)?)=(\d+)", part):
                found[f"{section}.{name}" if section else name] = float(n)
    else:
        for n, name in re.findall(r"([\d.]+)(?: s)? ([a-z' ]+?)(?=[,;)(]|$)", text):
            found[name.strip()] = float(n)
    return found


def at(lines, end):
    """The last counts of each (vCPU, kind) before line `end`."""
    last = {}
    for line in lines[:end]:
        m = LINE.search(line)
        if m:
            kind, vcpu, text = m.groups()
            found = numbers(kind, text)
            if found:
                last.setdefault((vcpu, kind), {}).update(found)
    return last


def main():
    if len(sys.argv) < 3:
        sys.exit(__doc__)
    log, apps = sys.argv[1], sys.argv[2]
    first = sys.argv[3] if len(sys.argv) > 3 else "settled"
    second = sys.argv[4] if len(sys.argv) > 4 else "collect"
    with open(apps, encoding="utf-8", errors="replace") as f:
        marks = {p[1]: int(p[2]) for p in (line.split() for line in f) if len(p) == 3 and p[0] == "PHASE-LINE"}
    with open(log, encoding="utf-8", errors="replace") as f:
        lines = f.read().split("\n")
    before, after = at(lines, marks[first]), at(lines, marks[second])
    for kind in KINDS:
        total = {}
        for (vcpu, k), counts in after.items():
            if k != kind:
                continue
            for name, n in counts.items():
                total[name] = total.get(name, 0) + n - before.get((vcpu, k), {}).get(name, 0)
        if total:
            print(f"{kind}: " + " ".join(f"{name}={round(n, 2):g}" if n < 1e6 else f"{name}={n / 1e6:.1f}M" for name, n in total.items()))


if __name__ == "__main__":
    main()
