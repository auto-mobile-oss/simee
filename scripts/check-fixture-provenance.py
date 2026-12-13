#!/usr/bin/env python3
"""Check that every test fixture directory records where its files came from (#4111).

A fixture directory is any directory that holds tracked files under a `testdata/` or `fixtures/`
directory (the root itself counts). It is covered when it, or a directory above it up to that
root, has a `provenance.jsonc` (device, OS, command, date; `scripts/capture-fixture.py` writes
one). scripts/check-fixture-provenance-baseline.txt lists the directories that predate the check;
the list only shrinks: a listed directory that is now covered or gone is an error, delete its line.

  scripts/check-fixture-provenance.py          # check; exit 1 with what to fix
  scripts/check-fixture-provenance.py --list   # print the uncovered directories (the baseline's content)

Run it with `python3 -I`. SIMEE_PROV_ROOT points it at another tree (the script's test).
"""
import os, re, subprocess, sys

ROOT = os.environ.get("SIMEE_PROV_ROOT") or os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BASELINE = os.path.join(ROOT, "scripts", "check-fixture-provenance-baseline.txt")
RECORD = "provenance.jsonc"
FIXTURE_ROOT = re.compile(r"(^|/)(testdata|fixtures)$")
IN_FIXTURES = re.compile(r"(^|/)(testdata|fixtures)/")


def tracked_files():
    out = subprocess.run(
        ["git", "-C", ROOT, "ls-files", "-z", "--cached", "--others", "--exclude-standard"],
        check=True, capture_output=True,
    ).stdout.decode()
    return [f for f in out.split("\0") if f and os.path.exists(os.path.join(ROOT, f))]


def uncovered(files):
    dirs, records = set(), set()
    for f in files:
        if not IN_FIXTURES.search(f):
            continue
        d = os.path.dirname(f)
        dirs.add(d)
        if os.path.basename(f) == RECORD:
            records.add(d)

    def covered(d):
        while d:
            if d in records:
                return True
            if FIXTURE_ROOT.search(d):
                return False
            d = os.path.dirname(d)
        return False

    return sorted(d for d in dirs if not covered(d))


def main():
    missing = uncovered(tracked_files())
    if "--list" in sys.argv:
        print("\n".join(missing))
        return 0
    base = set(l.strip() for l in open(BASELINE) if l.strip()) if os.path.exists(BASELINE) else set()
    errors = []
    for d in missing:
        if d not in base:
            errors.append(
                f"{d}: no {RECORD} here or above it; capture it with scripts/capture-fixture.py "
                f"or write one (summary, source, capturedOn, date) beside the files"
            )
    for d in sorted(base - set(missing)):
        why = "now has a record" if os.path.isdir(os.path.join(ROOT, d)) else "is gone"
        errors.append(f"{d}: {why}; delete it from scripts/check-fixture-provenance-baseline.txt")
    for e in errors:
        print("check-fixture-provenance:", e, file=sys.stderr)
    return 1 if errors else 0


sys.exit(main())
