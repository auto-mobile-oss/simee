#!/usr/bin/env python3
"""Date a CHANGELOG's Unreleased section for scripts/release.sh.

    release-changelog.py <version> <date> [CHANGELOG.md]

The "## [Unreleased]" heading keeps its place; the entries under it move under a new
"## [<version>] - <date>" heading. Only a line that is exactly the heading counts: the intro
may mention it in prose or backticks.
"""
import pathlib
import re
import sys

HEADING = re.compile(r"^## \[Unreleased\]$", re.MULTILINE)


def release(text: str, version: str, day: str) -> str:
    m = HEADING.search(text)
    if m is None:
        sys.exit("CHANGELOG.md has no '## [Unreleased]' section")
    return text[: m.end()] + f"\n\n## [{version}] - {day}" + text[m.end() :]


if __name__ == "__main__":
    version, day = sys.argv[1], sys.argv[2]
    p = pathlib.Path(sys.argv[3] if len(sys.argv) > 3 else "CHANGELOG.md")
    p.write_text(release(p.read_text(), version, day))
