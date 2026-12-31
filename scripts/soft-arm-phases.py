#!/usr/bin/env python3
"""Says when each phase of an Android boot on simee's own arm64 CPU came, from the guest's logcat (#6233).

  python3 -I scripts/soft-arm-phases.py <logcat.txt> [ps.txt]

`scripts/soft-arm-android.sh` writes the logcat (`SystemServerTiming:D *:I`). Times are the guest's clock in seconds
after its first line, so a boot's phases can be compared between runs; the last column is how long a phase took (until
the next mark). A mark the log doesn't have is left out. With `ps.txt` (what `SOFT_ARM_PS=1` makes, `ps -A -o TIME,PID,NAME` every
5 minutes) it also lists the processes that used the most CPU time, by name, at the last sample that had them.
"""
import re
import sys

# What the guest's log says when a phase starts, in the order they come.
MARKS = [
    ("system_server starts", "Entered the Android system server"),
    ("package manager starts", "SystemServerTiming: StartPackageManagerService"),
    ("package scan done", "Finished scanning system apps"),
    ("first-boot dexopt starts", "Starting boot dexopt for reason"),
    ("first-boot dexopt done", "SystemServerTiming: PerformFstrimIfNeeded"),
    ("activity manager ready", "SystemServerTiming: PhaseActivityManagerReady"),
    ("third-party apps can start", "SystemServerTiming: PhaseThirdPartyAppsCanStart"),
    ("system ui starts", "SystemServerTiming: StartSystemUI"),
    ("fallback home shown", "Displayed com.android.settings/.FallbackHome"),
    ("launcher process starts", "Start proc"),
    ("locked boot completed", "LOCKED_BOOT_COMPLETED"),
]
LINE = re.compile(r"^\d+-\d+ (\d+):(\d+):(\d+\.\d+)")
RESULT = re.compile(r"Dexopt result: .*actualCompilerFilter=([a-z-]+), status=([A-Z_]+)")


def seconds(line):
    m = LINE.match(line)
    return int(m[1]) * 3600 + int(m[2]) * 60 + float(m[3]) if m else None


def cpu_seconds(text):
    """`[[dd-]hh:]mm:ss` as seconds."""
    days, _, rest = text.rpartition("-")
    parts = [int(p) for p in rest.split(":")]
    secs = 0
    for p in parts:
        secs = secs * 60 + p
    return secs + (int(days) * 86400 if days else 0)


def processes(path):
    """Each process's most CPU time over the samples, by name, as (seconds, name)."""
    best = {}
    with open(path, errors="replace") as f:
        for line in f:
            fields = line.split(None, 2)
            if len(fields) == 3 and re.fullmatch(r"(\d+-)?(\d+:)?\d+:\d+", fields[0]) and fields[1].isdigit():
                name = fields[2].strip()
                best[(fields[1], name)] = max(best.get((fields[1], name), 0), cpu_seconds(fields[0]))
    by_name = {}
    for (_, name), secs in best.items():
        by_name[name] = by_name.get(name, 0) + secs
    return sorted(((secs, name) for name, secs in by_name.items()), reverse=True)


def main(path, ps=None):
    with open(path, errors="replace") as f:
        lines = f.read().splitlines()
    start = next((t for t in map(seconds, lines) if t is not None), None)
    if start is None:
        sys.exit(f"soft-arm-phases: {path} has no log lines")
    found = []
    for name, needle in MARKS:
        for line in lines:
            t = seconds(line)
            if t is not None and needle in line and (name != "launcher process starts" or "launcher3" in line):
                found.append((name, (t - start) % 86400))
                break
    for i, (name, at) in enumerate(found):
        took = f"{found[i + 1][1] - at:7.0f} s" if i + 1 < len(found) else ""
        print(f"{at:7.0f} s  {name:28} {took}")
    results = {}
    for line in lines:
        m = RESULT.search(line)
        if m:
            results[m.groups()] = results.get(m.groups(), 0) + 1
    for (flt, status), n in sorted(results.items()):
        print(f"{n:7} packages dexopted with filter {flt}: {status}")
    if ps:
        for secs, name in processes(ps)[:25]:
            print(f"{secs:7} s of CPU  {name}")


if __name__ == "__main__":
    if not 2 <= len(sys.argv) <= 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
