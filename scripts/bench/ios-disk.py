#!/usr/bin/env python3
"""Per-directory disk growth of an iOS simulator's data, between two points in time.

  ios-disk.py snap DEVICE_DIR OUT.json
  ios-disk.py diff BEFORE.json AFTER.json OUT.json [--depth N]
  ios-disk.py report [--top K] ARM=FILE...      (FILE is a `diff` output; ARM may repeat)

`snap` records every file under DEVICE_DIR (a simulator's directory: data/, device.plist): its
mtime, logical size and allocated bytes (st_blocks * 512). A clone shares every unchanged file with
its golden, so what a boot adds is the files new or rewritten since the snapshot taken right after
the clone: `diff` sums the allocated bytes of those, by directory (the first N components, default
6, of the path under DEVICE_DIR). That is private bytes by directory without reading APFS clone
IDs. Two limits: a file written in place with its size and mtime unchanged is missed (rare), and
a compressed file (decmpfs) allocates about 0 in st_blocks, so the logical column is kept beside it.
Run it with `python3 -I`.
"""

import json
import os
import statistics
import sys


def snap(root, out):
    files = {}
    stack = [root]
    while stack:
        d = stack.pop()
        try:
            it = os.scandir(d)
        except OSError:
            continue
        with it:
            for e in it:
                try:
                    st = e.stat(follow_symlinks=False)
                except OSError:
                    continue
                if e.is_dir(follow_symlinks=False):
                    stack.append(e.path)
                else:
                    files[os.path.relpath(e.path, root)] = [st.st_mtime_ns, st.st_size, st.st_blocks * 512]
    with open(out, "w") as f:
        json.dump(files, f)
    print(len(files), sum(v[2] for v in files.values()))


def group(path, depth):
    parts = path.split(os.sep)
    return os.sep.join(parts[:depth]) if len(parts) > depth else os.sep.join(parts[:-1]) or "."


def diff(before, after, out, depth):
    with open(before) as f:
        b = json.load(f)
    with open(after) as f:
        a = json.load(f)
    groups = {}

    def g(k):
        return groups.setdefault(group(k, depth), {"grown": 0, "logical": 0, "net": 0, "files": 0})

    for k, v in a.items():
        old = b.get(k)
        if old is None or old[0] != v[0] or old[1] != v[1]:
            r = g(k)
            r["grown"] += v[2]
            r["logical"] += v[1]
            r["files"] += 1
        g(k)["net"] += v[2] - (old[2] if old else 0)
    for k, v in b.items():
        if k not in a:
            g(k)["net"] -= v[2]
    total = {key: sum(r[key] for r in groups.values()) for key in ("grown", "logical", "net", "files")}
    with open(out, "w") as f:
        json.dump({"depth": depth, "total": total, "groups": groups}, f)
    print(total["grown"], total["net"], total["files"])


def report(args, top):
    arms = {}
    for a in args:
        arm, _, path = a.partition("=")
        with open(path) as f:
            arms.setdefault(arm, []).append(json.load(f))
    for arm, runs in arms.items():
        keys = {k for r in runs for k in r["groups"]}
        empty = {"grown": 0, "logical": 0}
        rows = []
        for k in keys:
            vals = [r["groups"].get(k, empty) for r in runs]
            rows.append((statistics.median(v["grown"] for v in vals), statistics.median(v["logical"] for v in vals), k))
        rows.sort(reverse=True)
        tot = statistics.median(r["total"]["grown"] for r in runs)
        print(f"\n{arm} ({len(runs)} runs): median private growth {tot / 1e6:.1f} MB\n")
        print("| directory | allocated MB (median) | logical MB (median) |\n|---|---|---|")
        for alloc, logical, k in rows[:top]:
            print(f"| `{k}` | {alloc / 1e6:.1f} | {logical / 1e6:.1f} |")


def main(argv):
    if len(argv) >= 4 and argv[1] == "snap":
        snap(argv[2], argv[3])
    elif len(argv) >= 5 and argv[1] == "diff":
        depth = int(argv[argv.index("--depth") + 1]) if "--depth" in argv else 6
        diff(argv[2], argv[3], argv[4], depth)
    elif len(argv) >= 3 and argv[1] == "report":
        rest = argv[2:]
        top = 12
        if "--top" in rest:
            i = rest.index("--top")
            top = int(rest[i + 1])
            del rest[i : i + 2]
        report(rest, top)
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
