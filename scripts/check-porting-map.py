#!/usr/bin/env python3
"""Fail when the porting map names a simee method that is not in `METHODS` (#2537, #1764).

Reads the "Porting map" section of docs/automobile-tool-matrix.md: in each table whose header
has a "simee method" column, the leading backticked names of that column must be rows of
crates/sim-api/src/methods.rs's METHODS. `none` and `simee` (the CLI itself) are allowed.
"""
import re
import sys
from pathlib import Path

root = Path(__file__).resolve().parent.parent
src = (root / "crates/sim-api/src/methods.rs").read_text()
table = src[src.index("pub const METHODS") :]
table = table[: table.index("\n];")]
methods = set(re.findall(r'^    \(\s*"([a-z_0-9]+)",', table, re.M))
if len(methods) < 100:
    sys.exit(f"check-porting-map: read only {len(methods)} methods from methods.rs; the table's layout changed")

doc = (root / "docs/automobile-tool-matrix.md").read_text()
if "## Porting map" not in doc:
    sys.exit("check-porting-map: docs/automobile-tool-matrix.md has no 'Porting map' section")
section = doc.split("## Porting map", 1)[1]

allowed = {"none", "simee"}
bad = []
col = None
for line in section.splitlines():
    if not line.startswith("|"):
        col = None
        continue
    cells = [c.strip() for c in line.strip().strip("|").split("|")]
    if col is None:
        col = next((i for i, c in enumerate(cells) if c.lower() == "simee method"), -1)
        continue
    if col < 0 or set(cells[0]) <= {"-", " "} or col >= len(cells):
        continue
    names = []
    for n, part in enumerate(re.split(r",\s*(?![^()]*\))", cells[col])):
        m = re.match(r"\s*`([a-z_0-9]+)`(.*)", part)
        if m and (n == 0 or re.fullmatch(r"\s*(\(.*\))?\s*", m.group(2))):
            names.append(m.group(1))
    bad += [(n, cells[0][:60]) for n in names if n not in methods and n not in allowed]

for name, row in bad:
    print(f"docs/automobile-tool-matrix.md: `{name}` is not in METHODS (row: {row}); fix the name or mark the row `none`")
sys.exit(1 if bad else 0)
