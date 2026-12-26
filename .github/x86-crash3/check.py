#!/usr/bin/env python3
"""Throwaway (#5377): after a job's first pair, are the arms what they say, and on KVM? Looks at no crash.  check.py <out>"""
import json, re, sys
from pathlib import Path

out, wrong = Path(sys.argv[1]), []
for row in map(json.loads, (out / "rows.jsonl").read_text().splitlines()[:2]):
    log = (out / f"{row['group']}-{row['pair']}-{row['arm']}" / "log").read_text(errors="replace")
    lines = re.findall(r"\] Command line: (.*)", log)
    shifts = [[w for w in l.split() if w.startswith("page_shift")] for l in lines]
    want = ["page_shift=14"] if row["arm"] == "shipped" else []
    ok = {
        "kernel arguments": bool(shifts) and all(s == want for s in shifts),
        "KVM": "emu: guest CPU on KVM, on simee's own x86 board" in log,
        "image as shipped": bool(row["shipped_image"]),
        "guest page size": not row["boot_s"] or row["page"] == {"shipped": "16384", "flat": "4096"}[row["arm"]],
    }
    print("ARM", row["arm"], "boot", row["boot_s"], "page", row["page"], "page_shift", shifts, ok, flush=True)
    wrong += [f"{row['arm']}: {k}" for k, v in ok.items() if not v]
sys.exit("WRONG ARM: " + "; ".join(wrong) if wrong else 0)
