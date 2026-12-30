#!/usr/bin/env python3
"""The failed tests of a Bazel run of the on-device modules, with their stacks and each target's counts.

Bazel shows a failed target's log only up to 1 MB, and drops it whole past that (#5027). Each target's
test.xml has the failures whatever the log's size.

    scripts/ondevice-test-failures.py LOGS [NEWER]

LOGS is bazel-testlogs/ondevice/android; with NEWER, only reports written after that file are read.
A target that left a log and no report (its JVM was killed) gets the log's last lines."""

import pathlib
import sys
import xml.etree.ElementTree as ET

STACK_LINES = 60  # of one test
TESTS = 100  # of one target
LOG_LINES = 40


def report(xml):
    """(the failed tests' text, the counts line) of a test.xml."""
    cases = list(ET.parse(xml).getroot().iter("testcase"))
    failed, skipped, shown = 0, 0, []
    for case in cases:
        skipped += case.find("skipped") is not None
        bad = next((c for c in case if c.tag in ("failure", "error")), None)
        if bad is None:
            continue
        failed += 1
        if failed <= TESTS:
            stack = (bad.text or bad.get("message") or "").rstrip().splitlines()
            more = [f"\t... {len(stack) - STACK_LINES} more lines"] if len(stack) > STACK_LINES else []
            shown.append("\n".join([f"{bad.tag} {case.get('classname')}#{case.get('name')}", *stack[:STACK_LINES], *more]))
    if failed > TESTS:
        shown.append(f"... {failed - TESTS} more failed tests")
    return shown, failed, f"{len(cases)} tests: {failed} failed, {skipped} skipped"


def main(logs, newer=None):
    logs = pathlib.Path(logs)
    after = pathlib.Path(newer).stat().st_mtime if newer else 0
    # Follows no link: the caller resolves bazel-testlogs. A sharded target has a directory per shard.
    for log in sorted(logs.rglob("test.log")):
        if log.stat().st_mtime < after:
            continue
        target = f"//ondevice/android/{log.parent.relative_to(logs)}"
        xml = log.with_name("test.xml")
        try:
            shown, failed, counts = report(xml)
        except (OSError, ET.ParseError) as e:
            tail = log.read_text(errors="replace").splitlines()[-LOG_LINES:]
            print(f"\n== {target}: no test report ({e}); its log ends:", *tail, sep="\n")
            continue
        if failed:
            print(f"\n== {target}: {counts}", *shown, sep="\n")


if __name__ == "__main__":
    if len(sys.argv) not in (2, 3):
        sys.exit(__doc__)
    main(*sys.argv[1:])
