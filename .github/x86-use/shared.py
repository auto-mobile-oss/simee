#!/usr/bin/env python3
"""The tables of `x86-use-github.yml` with 6 runners: `shared.py DIR`, where DIR holds the run's artifacts `use-PART-RUNNER`.

Fixed on 2026-12-26, before the first of these runs, for docs/research/bench-protocol.md's "Shared hosted machines":

- `boot`, `ui` and `work`, each on 6 runners with 3 rounds, `qemu` (patched QEMU) and `soft` (what a user without KVM gets), both a6bcd51aa.
  A pair is one round of one runner. Both arms of a pair ran on that runner one after the other; which is first turns with the round and the runner.
- The rows are those of `COUNT` in x86-use.py, all of them, whatever they show. A row is listed only with all 18 pairs.
- A row has the median of each arm's 18 numbers, and the mean of the 18 changes (soft / qemu - 1) with its 95 % interval. The interval is the wider
  one of two: Student's t over the 18 pairs, and over the 6 runners' means, since the pairs of a runner aren't independent.
  With zero inside, it is written "no clear change". The noise budgets don't apply: the interval stands in their place.
- A job that fails, or is stopped by its time, runs again from nothing, at most twice; each is counted in the text, as is each boot that failed and
  each cell thrown away. No job runs again because of what it shows. A part with fewer than 6 whole runners isn't published.
- The run of 5 rounds on one runner a part (51993431363) isn't mixed in. It was read before this was written, and is named beside the table if a
  row's direction differs.
- Steal reads 0 on these runners whatever happens, so nothing is claimed about it.
"""
import ast, json, math, re, statistics, sys
from pathlib import Path

T95 = {5: 2.571, 17: 2.110}
here = Path(__file__).resolve().parent.parent


def constant(name):
    """One of x86-use.py's constants, read without running it: it wants a machine around it."""
    for node in ast.parse((here / "x86-use.py").read_text()).body:
        if isinstance(node, ast.Assign) and getattr(node.targets[0], "id", "") == name:
            return ast.literal_eval(node.value)
    raise KeyError(name)


def half(values):
    return T95[len(values) - 1] * statistics.stdev(values) / math.sqrt(len(values))


def rounds(folder):
    """{(what, arm): {round: its median}}"""
    each = {}
    for line in (folder / "samples.tsv").read_text().splitlines():
        r, arm, what, value = line.split("\t")
        try:
            each.setdefault((what, arm), {}).setdefault(int(r), []).append(float(value))
        except ValueError:
            pass
    return {k: {r: statistics.median(v) for r, v in by.items()} for k, by in each.items()}


def main(top):
    for part in ("boot", "ui", "work"):
        folders = sorted(p.parent for p in Path(top).glob(f"use-{part}-*/**/samples.tsv"))
        got = {f: rounds(f) for f in folders}
        hosts = [json.loads((f / "host-start.json").read_text())["cpu"] for f in folders]
        print(f"## {part}: {len(folders)} runners: " + ", ".join(f"{hosts.count(h)} {h}" for h in dict.fromkeys(hosts)), "")
        for f in folders:
            text = (f / "table.md").read_text()
            broken = text.split("**What didn't work**")[1].strip()
            if broken != "- nothing":
                print(f"{f}: {broken}")
        print("| Measure | qemu | soft | Change (95% interval) | Pairs |\n| --- | --- | --- | --- | --- |")
        for what in constant("COUNT")[part].splitlines():
            runners = []
            for each in got.values():
                q, s = each.get((what, "qemu"), {}), each.get((what, "soft"), {})
                runners.append([(q[r], s[r]) for r in sorted(q) if r in s and q[r]])
            pairs = [p for r in runners for p in r]
            if len(pairs) != 18 or len(runners) != 6 or any(len(r) != 3 for r in runners):
                print(f"| {what} | | | not listed | {len(pairs)} |")
                continue
            changes = [100 * (s / q - 1) for q, s in pairs]
            mean = statistics.mean(changes)
            wide = max(half(changes), half([statistics.mean(100 * (s / q - 1) for q, s in r) for r in runners]))
            low, high = mean - wide, mean + wide
            said = f"no clear change ({low:+.0f} to {high:+.0f})" if low <= 0 <= high else f"{mean:+.0f}% ({low:+.0f} to {high:+.0f})"
            q, s = (statistics.median(p[i] for p in pairs) for i in (0, 1))
            print(f"| {what} | {q:.4g} | {s:.4g} | {said} | 18 |")
        print()


if __name__ == "__main__":
    main(sys.argv[1])
