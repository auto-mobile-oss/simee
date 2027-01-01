#!/usr/bin/env python3
"""Medians of the cold starts in a starts.txt written by soft-arm-starts.sh (#6235).

    python3 -I scripts/soft-arm-starts-summary.py STARTS.TXT [--skip N]

A `START <label>-<n> total T wait W` line belongs to the group `<label>`; the last `-<n>` is the round. Prints each group in
file order: its rounds' WaitTime in ms, the median of all and of the rounds after the first `--skip` (default 1: the first
start after a change is its own case), and `MS` lines (commands' times) beside them. Compare only files of one job.
"""
import argparse
import re
import statistics
import sys


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("file")
    ap.add_argument("--skip", type=int, default=1)
    args = ap.parse_args()
    groups, order, times = {}, [], []
    with open(args.file, errors="replace") as f:
        for line in f:
            m = re.search(r"START (\S+)-(\d+) total (\S+) wait (\d+)", line)
            if m:
                g = m.group(1)
                if g not in groups:
                    groups[g] = []
                    order.append(g)
                groups[g].append(int(m.group(4)))
                continue
            m = re.search(r"MS (\S+) (\d+)", line)
            if m:
                times.append((m.group(1), int(m.group(2))))
    for g in order:
        w = groups[g]
        rest = w[args.skip:] or w
        print(f"{g:44} n={len(w):2} all {statistics.median(w):7.0f}  after {args.skip}: {statistics.median(rest):7.0f}  first {w[0]:6}  {' '.join(map(str, w))}")
    for name, v in times:
        print(f"MS {name:40} {v / 1000:9.1f} s")
    return 0


if __name__ == "__main__":
    sys.exit(main())
