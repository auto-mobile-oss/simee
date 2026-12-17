#!/usr/bin/env python3
"""The critical path and the idle CPUs of a `cargo --timings` report (#4293).

  cargo clippy --all-targets --profile ci --timings
  python3 -I scripts/cargo-timings-chain.py target/cargo-timings/cargo-timing-<stamp>.html [--top 20]

Reads the report's `UNIT_DATA` (each unit's start, duration and the units its finish or its metadata
unblocked) and `CONCURRENCY_DATA`, then walks back from the last unit to finish: each unit's
predecessor is the one that unblocked it last. Prints that chain, the units on it that ran with fewer
than three others active (idle CPUs beside them on a 4-CPU host), the slowest units and the slowest
build-script runs. The chain is the longest wait, not a proof of what to split: a build that keeps
every CPU busy (the average active count says) is bound by total CPU work, not by the chain.
"""

import json
import re
import sys


def table(html, name):
    m = re.search(rf"const {name} = (\[.*?\n\]);", html, re.S)
    if not m:
        sys.exit(f"cargo-timings-chain: no {name} in the report (a cargo that writes another format?)")
    return json.loads(m.group(1))


def active_beside(conc, a, b):
    total = span = 0.0
    for i in range(len(conc) - 1):
        lo, hi = max(a, conc[i]["t"]), min(b, conc[i + 1]["t"])
        if hi > lo:
            total += (hi - lo) * conc[i]["active"]
            span += hi - lo
    return total / span if span else 0.0


def chain_of(units):
    by = {u["i"]: u for u in units}
    end = lambda u: u["start"] + u["duration"]
    pred = {}
    for u in units:
        for v in u["unblocked_units"] + u["unblocked_rmeta_units"]:
            if v not in pred or end(u) > pred[v][0]:
                pred[v] = (end(u), u["i"])
    cur, chain = max(units, key=end)["i"], []
    while cur is not None:
        chain.append(by[cur])
        cur = pred[cur][1] if cur in pred else None
    return chain[::-1]


def label(u):
    return f"{u['name']} {u['version']}{u['target']}"


def main(argv):
    top = int(argv[argv.index("--top") + 1]) if "--top" in argv else 20
    path = next(a for a in argv if a.endswith(".html"))
    html = open(path).read()
    units, conc = table(html, "UNIT_DATA"), table(html, "CONCURRENCY_DATA")
    wall = max(u["start"] + u["duration"] for u in units)
    mean = sum((conc[i + 1]["t"] - conc[i]["t"]) * conc[i]["active"] for i in range(len(conc) - 1)) / conc[-1]["t"]
    print(f"{len(units)} units, wall {wall:.0f} s, {sum(u['duration'] for u in units):.0f} s of unit time, {mean:.2f} units active on average")
    print("critical chain (start s, duration s, units active beside it):")
    chain = chain_of(units)
    for u in chain:
        print(f"  {u['start']:7.1f} {u['duration']:7.1f} {active_beside(conc, u['start'], u['start'] + u['duration']):4.1f}  {label(u)}")
    print("slowest units:")
    for u in sorted(units, key=lambda u: -u["duration"])[:top]:
        print(f"  {u['duration']:7.1f} s  start {u['start']:6.1f}  {label(u)}")
    print("slowest build-script runs:")
    runs = [u for u in units if "build-script (run)" in u["target"]]
    for u in sorted(runs, key=lambda u: -u["duration"])[:5]:
        print(f"  {u['duration']:7.1f} s  start {u['start']:6.1f}  {u['name']}")


if __name__ == "__main__":
    main(sys.argv[1:])
