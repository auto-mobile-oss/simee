#!/usr/bin/env python3
"""The slowest tests in nextest's JUnit report, and a gate on new slow ones (#3474).

    python3 -I scripts/ci/slow-tests.py [--report target/nextest/ci/junit.xml] [--top 10]
        [--budget 3] [--margin 0.25] [--baseline scripts/ci/slow-tests.baseline] [--write-baseline]

Prints a Markdown table of the --top slowest tests (binary, test, seconds) to stdout, for a job
summary. Exit 1 when a test that is not in the baseline took longer than --budget seconds, or one
that is took more than its recorded seconds times (1 + --margin). Exit 2 for a report or baseline
that is missing, empty or malformed. With GITHUB_ACTIONS set, each failure is also a ::warning::
annotation.

The baseline has one `binary test seconds` line per allowed slow test, sorted; blank lines and
lines starting with # are ignored. --write-baseline rewrites it from the report's tests over the
budget, which is how a slow test is accepted (or its recorded time raised).

    python3 -I scripts/ci/slow-tests.py --flaky [--report ...]

Lists the tests that failed and then passed on nextest's retry (a `<flakyFailure>` in the report,
#3943): a Markdown list for a job summary and, with GITHUB_ACTIONS set, a ::warning:: annotation
each. It warns only: exit 0 whether or not there are any, 2 for a report that is missing, empty or
malformed. A test that failed every try is not flaky: nextest fails the job for it, and here it gets
an `::error title=failed test::<binary> <test>` annotation under GITHUB_ACTIONS and a line in the
list. scripts/ci/stale_base.py compares those annotations between runs (#4324), so the message is
the test's name and nothing else.
"""

import argparse
import os
import sys
import xml.etree.ElementTree as ET

DEFAULT_REPORT = "target/nextest/ci/junit.xml"


class Bad(Exception):
    pass


def read_report(path):
    """The executed tests in the report as ({(binary, test): seconds}, [(binary, test)] that passed
    only on a retry, [(binary, test)] that failed every try), both lists sorted."""
    try:
        root = ET.parse(path).getroot()
    except (OSError, ET.ParseError) as e:
        raise Bad(f"cannot read the JUnit report {path}: {e}")
    tests = {}
    flaky = set()
    failed = set()
    for case in root.iter("testcase"):
        if case.find("skipped") is not None:
            continue
        try:
            secs = float(case.get("time", ""))
            binary, name = case.get("classname", ""), case.get("name", "")
        except ValueError:
            raise Bad(f"{path}: a testcase has no numeric time: {case.attrib}")
        if not binary or not name:
            raise Bad(f"{path}: a testcase has no classname or name: {case.attrib}")
        key = (binary, name)
        tests[key] = max(secs, tests.get(key, 0.0))
        if case.find("flakyFailure") is not None:
            flaky.add(key)
        # <failure> is a test that ran and failed or timed out, <error> one that could not start.
        if case.find("failure") is not None or case.find("error") is not None:
            failed.add(key)
    if not tests:
        raise Bad(f"{path}: the report has no test cases")
    return tests, sorted(flaky), sorted(failed)


def read_baseline(path):
    allowed = {}
    try:
        with open(path) as f:
            lines = f.read().splitlines()
    except FileNotFoundError:
        return allowed
    except OSError as e:
        raise Bad(f"cannot read the baseline {path}: {e}")
    for n, line in enumerate(lines, 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split()
        try:
            if len(parts) != 3:
                raise ValueError
            allowed[(parts[0], parts[1])] = float(parts[2])
        except ValueError:
            raise Bad(f"{path}:{n}: expected `binary test seconds`, got: {line}")
    return allowed


def report_failed(tests, failed):
    """The tests that failed every try; prints nothing when none did."""
    if not failed:
        return
    print(f"### Failed tests ({len(failed)} of {len(tests)} run)\n")
    for b, t in failed:
        print(f"- `{b} {t}`")
        if os.environ.get("GITHUB_ACTIONS"):
            # GitHub keeps the first 10 errors of a step; the list is sorted, so two runs with the
            # same failures keep the same ones.
            print(f"::error title=failed test::{b} {t}")
    print()


def report_flaky(tests, flaky):
    print(f"### Tests that passed only on a retry ({len(flaky)} of {len(tests)} run)\n")
    if not flaky:
        print("None.")
        return 0
    for b, t in flaky:
        print(f"- `{b} {t}`")
        if os.environ.get("GITHUB_ACTIONS"):
            print(f"::warning title=Flaky test::{b} {t} failed, then passed on nextest's retry")
    print(f"\n{len(flaky)} test(s) passed only on a retry. Fix them in the pull request that added "
          f"them, or file an issue (docs/development.md \"Flaky tests\").")
    return 0


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--report", default=DEFAULT_REPORT)
    ap.add_argument("--top", type=int, default=10)
    ap.add_argument("--budget", type=float, default=3.0, help="seconds a test not in the baseline may take")
    ap.add_argument("--margin", type=float, default=0.25, help="how far past its recorded time a baseline test may grow (fraction)")
    ap.add_argument("--baseline", default="scripts/ci/slow-tests.baseline")
    ap.add_argument("--write-baseline", action="store_true")
    ap.add_argument("--flaky", action="store_true", help="list the tests that failed, and those that passed only on a retry; warn only")
    args = ap.parse_args()

    try:
        tests, flaky, failed_tests = read_report(args.report)
        if args.flaky:
            report_failed(tests, failed_tests)
            return report_flaky(tests, flaky)
        if args.write_baseline:
            slow = sorted((k, s) for k, s in tests.items() if s > args.budget)
            with open(args.baseline, "w") as f:
                for (b, t), s in slow:
                    f.write(f"{b} {t} {s:.3f}\n")
            print(f"wrote {len(slow)} tests over {args.budget:g} s to {args.baseline}")
            return 0
        allowed = read_baseline(args.baseline)
    except Bad as e:
        print(f"slow-tests: {e}", file=sys.stderr)
        return 2

    ranked = sorted(tests.items(), key=lambda kv: (-kv[1], kv[0]))
    failures = []
    for (b, t), s in ranked:
        if (b, t) in allowed:
            limit = allowed[(b, t)] * (1 + args.margin)
            if s > limit:
                failures.append((b, t, s, f"grew from {allowed[(b, t)]:.3f} s to {s:.3f} s (limit {limit:.3f} s)"))
        elif s > args.budget:
            failures.append((b, t, s, f"took {s:.3f} s, over the {args.budget:g} s budget and not in the baseline"))
    failed = {(b, t) for b, t, _, _ in failures}

    print(f"### Slowest tests ({len(tests)} run)\n")
    print("| # | Binary | Test | Seconds | |")
    print("|--:|--------|------|--------:|---|")
    for i, ((b, t), s) in enumerate(ranked[: args.top], 1):
        flag = "over" if (b, t) in failed else ("baseline" if (b, t) in allowed else "")
        print(f"| {i} | {b} | `{t}` | {s:.3f} | {flag} |")
    for b, t, _, why in failures:
        print(f"\n- `{b} {t}` {why}")
        if os.environ.get("GITHUB_ACTIONS"):
            print(f"::warning title=Slow test::{b} {t} {why}")
    if failures:
        print(f"\n{len(failures)} slow test(s). Speed them up, or accept them with "
              f"`python3 -I scripts/ci/slow-tests.py --write-baseline`.")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
