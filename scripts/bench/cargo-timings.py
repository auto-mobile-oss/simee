#!/usr/bin/env python3
"""Reads the HTML `cargo --timings` writes (#2634): the units' times, the critical path.

  python3 -I scripts/bench/cargo-timings.py cargo-timing.html [--prefix simee-core] [--json]

Prints, one `key<TAB>value` line each (or JSON with --json):
  wall            the end of the last unit, in seconds: the build's wall time as cargo saw it
  unit_sum        the sum of every unit's duration (rustc runs several threads per unit, so this
                  is not CPU time: rusage's is, and build-times.sh records that)
  critical_s      the sum of the durations on the critical path
  critical        the path, first unit first: `name target duration`, joined by ` > `
  unit:NAME LABEL the duration of each unit whose name is --prefix (default simee-core)

The critical path walks back from the unit that ends last: its predecessor is the unit that
unblocked it last (a unit unblocks its dependents when it finishes, and a dependent that needs
only metadata when its frontend does). With fewer jobs than CPUs the path includes waits for a
job slot, which the units alone don't show.
"""
import json
import re
import sys


def load(path):
    text = open(path, encoding="utf-8").read()
    m = re.search(r"const UNIT_DATA = (\[.*?\]);\n", text, re.S)
    if not m:
        raise SystemExit(f"cargo-timings: no UNIT_DATA in {path}")
    return json.loads(m.group(1))


def label(u):
    t = (u.get("target") or "").strip()
    if not t:
        return "lib"
    if t.endswith('"lib" (test)'):
        return "lib test"
    m = re.match(r'(\S+) "([^"]+)"(?: \((\w+)\))?', t)
    if not m:
        return t
    return f"{m.group(1)} {m.group(3) or m.group(2)}"


def unit_name(u):
    return f"{u['name']} {label(u)}"


def frontend_end(u):
    for sec in u.get("sections") or []:
        if sec[0] == "frontend":
            return u["start"] + sec[1]["end"]
    return u["start"] + u["duration"]


def critical_path(units):
    by_i = {u["i"]: u for u in units}
    unlocked_at = {}
    for u in units:
        for j in u.get("unblocked_units", []):
            unlocked_at.setdefault(j, []).append((u["start"] + u["duration"], u["i"]))
        for j in u.get("unblocked_rmeta_units", []):
            unlocked_at.setdefault(j, []).append((frontend_end(u), u["i"]))
    cur = max(units, key=lambda u: (u["start"] + u["duration"], u["i"]))
    path = [cur]
    seen = {cur["i"]}
    while cur["i"] in unlocked_at:
        t, pi = max(unlocked_at[cur["i"]])
        if pi in seen or pi not in by_i:
            break
        cur = by_i[pi]
        seen.add(pi)
        path.append(cur)
    return list(reversed(path))


def summarize(units, prefix):
    path = critical_path(units)
    return {
        "wall": round(max(u["start"] + u["duration"] for u in units), 1),
        "unit_sum": round(sum(u["duration"] for u in units), 1),
        "critical_s": round(sum(u["duration"] for u in path), 1),
        "critical": [{"unit": unit_name(u), "start": u["start"], "duration": u["duration"]} for u in path],
        "units": {unit_name(u): u["duration"] for u in sorted(units, key=lambda u: unit_name(u)) if u["name"] == prefix},
    }


def main(argv):
    args = [a for a in argv if not a.startswith("--")]
    prefix = "simee-core"
    if "--prefix" in argv:
        prefix = argv[argv.index("--prefix") + 1]
        args = [a for a in args if a != prefix]
    if len(args) != 1:
        sys.stderr.write(__doc__)
        return 2
    s = summarize(load(args[0]), prefix)
    if "--json" in argv:
        json.dump(s, sys.stdout, indent=2, sort_keys=True)
        print()
        return 0
    print(f"wall\t{s['wall']}")
    print(f"unit_sum\t{s['unit_sum']}")
    print(f"critical_s\t{s['critical_s']}")
    print("critical\t" + " > ".join(f"{p['unit']} {p['duration']}s" for p in s["critical"]))
    for k, v in s["units"].items():
        print(f"unit:{k}\t{v}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
