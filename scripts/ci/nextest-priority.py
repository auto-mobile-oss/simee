#!/usr/bin/env python3
"""Prints the nextest `priority` overrides for the tests that are slow in every given run (#4251).

  python3 -I scripts/ci/nextest-priority.py [--tiers S:P,...] INPUT...

An INPUT is a nextest JUnit report (`target/nextest/ci/junit.xml`, `.xml`) or the text of a job log
(`gh api repos/OWNER/REPO/actions/jobs/ID/logs`) holding nextest's `PASS [ 1.234s] binary test`
lines. A test counts when every input has it; its time is the median over the inputs. A test
slower than a tier's seconds gets that tier's priority (default `5:100,2:50`: nextest starts the
higher priority first, so the slowest ones don't end up last). The output is the TOML block to
paste into `.config/nextest.toml`; the comment above it names how it was made.
"""

import argparse
import re
import statistics
import sys
import xml.etree.ElementTree as ET

LINE = re.compile(r"(?:PASS|FLAKY \d+/\d+) \[\s*([\d.]+)s\] (\S+) (\S+)\s*$")
ANSI = re.compile(r"\x1b\[[0-9;]*m")


def read(path):
    """{(binary id, test name): seconds} from one input."""
    times = {}
    if path.endswith(".xml"):
        for case in ET.parse(path).getroot().iter("testcase"):
            if case.find("failure") is None and case.find("error") is None:
                times[(case.get("classname"), case.get("name"))] = float(case.get("time"))
    else:
        with open(path, encoding="utf-8", errors="replace") as f:
            for line in f:
                m = LINE.search(ANSI.sub("", line))
                if m:
                    times[(m[2], m[3])] = float(m[1])
    return times


def slow_set(runs, tiers):
    """[(priority, [(binary id, test, median seconds)])] highest priority first."""
    common = set(runs[0])
    for run in runs[1:]:
        common &= set(run)
    medians = {k: statistics.median(run[k] for run in runs) for k in common}
    out = []
    for seconds, priority in sorted(tiers, reverse=True):
        taken = {k: m for k, m in medians.items() if m >= seconds}
        for k in taken:
            del medians[k]
        rows = sorted(((b, t, m) for (b, t), m in taken.items()), key=lambda r: (-r[2], r[0], r[1]))
        if rows:
            out.append((priority, rows))
    return out


def render(tiers, inputs):
    lines = [
        f"# Generated from {inputs} run(s) by scripts/ci/nextest-priority.py (docs/development.md",
        '# "Test order"): the tests slower than the tier\'s seconds in every run start first, so the',
        "# slowest don't begin last. Overrides in the default profile apply to every profile.",
    ]
    for priority, rows in tiers:
        lines += ["[[profile.default.overrides]]", "filter = '''"]
        terms = [f"(binary_id(={b}) & test(={t}))" for b, t, _ in rows]
        lines.append("    " + "\n  | ".join(terms))
        lines += ["'''", f"priority = {priority}", ""]
    return "\n".join(lines)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("inputs", nargs="+")
    ap.add_argument("--tiers", default="5:100,2:50", help="SECONDS:PRIORITY,... (default %(default)s)")
    a = ap.parse_args()
    try:
        tiers = [(float(s), int(p)) for s, p in (t.split(":") for t in a.tiers.split(","))]
    except ValueError:
        print("nextest-priority: --tiers is SECONDS:PRIORITY,...", file=sys.stderr)
        return 2
    runs = [read(p) for p in a.inputs]
    if any(not r for r in runs):
        print("nextest-priority: an input has no passed tests", file=sys.stderr)
        return 2
    print(render(slow_set(runs, tiers), len(runs)))
    return 0


if __name__ == "__main__":
    sys.exit(main())
