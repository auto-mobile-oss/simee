#!/usr/bin/env python3
"""first.py LABEL FACTS FILE PATTERN -- COMMAND...: a command's wall time, and when FILE (or - for its
own output) first held PATTERN: the first test's result."""
import os, subprocess, sys, tempfile, time

i = sys.argv.index("--")
label, facts, path, pat = sys.argv[1:i]
own = tempfile.NamedTemporaryFile()
watch = own.name if path == "-" else path
if path != "-" and os.path.exists(path):
    os.unlink(path)
t0 = time.monotonic()
p = subprocess.Popen(sys.argv[i + 1 :], stdout=own, stderr=subprocess.STDOUT)
first = None
while p.poll() is None:
    if first is None and os.path.exists(watch) and pat.encode() in open(watch, "rb").read():
        first = time.monotonic() - t0
    time.sleep(0.02 if first is None else 0.1)
wall = time.monotonic() - t0
line = f"TIME {label}: first test {first and round(first, 2)} s, all {wall:.2f} s, exit {p.returncode}"
print(line)
open(facts, "a").write(line + "\n")
