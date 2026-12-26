#!/usr/bin/env python3
"""What a host does while nothing of ours runs: `idle.py SECONDS`.

The 1-minute load every 10 s, and the threads that make it: those that run or wait for a disk, looked at 4 times a second, by name. The kernel's
load counts just these two states. This program is left out.
"""

import collections
import os
import sys
import time
from pathlib import Path


def busy():
    for stat in Path("/proc").glob("[0-9]*/task/[0-9]*/stat"):
        if stat.parts[2] == str(os.getpid()):
            continue
        try:
            name, _, rest = stat.read_text().partition("(")[2].rpartition(")")
        except OSError:
            continue
        if (state := rest.split()[0]) in "RD":
            yield name, state


def main():
    seen, looks, ends = collections.Counter(), 0, time.monotonic() + float(sys.argv[1])
    shown = 0.0
    while time.monotonic() < ends:
        seen.update(set(busy()))
        looks += 1
        if time.monotonic() - shown >= 10:
            shown = time.monotonic()
            print(time.strftime("[%H:%M:%S]"), "load", Path("/proc/loadavg").read_text().strip(), flush=True)
        time.sleep(0.25)
    print(f"running (R) or waiting for a disk (D), in % of {looks} looks:")
    for (name, state), n in seen.most_common(15):
        print(f"  {100 * n / looks:5.1f} {state} {name}")


if __name__ == "__main__":
    main()
