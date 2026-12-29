#!/usr/bin/env python3
"""Deletes the older copies of each program in Cargo directories (`deps`, `examples`), where every changed build leaves one more.

    python3 -I scripts/ci/drop-old-programs.py <dir>...

Cargo names a program `<name>-<16 hex digits>`, with no extension on macOS and Linux. The newest of each name stays. Cargo builds a
program again when it is missing, so a wrong guess costs that crate's compile, never a wrong build. Libraries stay: several versions of
one name are in use at once. A directory that is a link is left alone. self-hosted-mac.sh runs it, when no build does.
"""

import os
import re
import stat
import sys

PROGRAM = re.compile(r"(.+)-[0-9a-f]{16}")


def drop(directory: str) -> int:
    """Bytes freed in `directory`."""
    if os.path.islink(directory) or not os.path.isdir(directory):
        return 0
    copies: dict[str, list[tuple[int, str, int]]] = {}
    for entry in os.scandir(directory):
        name = PROGRAM.fullmatch(entry.name)
        info = entry.stat(follow_symlinks=False)
        if name and stat.S_ISREG(info.st_mode) and info.st_mode & stat.S_IXUSR:
            copies.setdefault(name[1], []).append((info.st_mtime_ns, entry.path, info.st_blocks * 512))
    freed = 0
    for files in copies.values():
        for _, path, size in sorted(files)[:-1]:
            os.unlink(path)
            freed += size
    return freed


if __name__ == "__main__":
    print(f"older copies of test programs: {sum(map(drop, sys.argv[1:])) / 1e9:.1f} GB removed")
