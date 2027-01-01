"""One-off: the generated code lavapipe's threads were sampled in, from the live process.

Usage: jit-dump.py PID SAMPLES.gz OUT. Writes OUT/<address>.bin for each executable mapping with samples and OUT/ips.tsv.
"""
import collections
import gzip
import os
import sys

pid, samples, out = sys.argv[1:]
os.makedirs(out, exist_ok=True)
ips = collections.Counter()
comm, top = "", False
with gzip.open(samples, "rt", errors="replace") as f:
    for line in f:
        if not line.strip():
            comm = ""
        elif not comm:
            comm, top = line.strip(), True
        elif top:
            top = False
            if comm.startswith("llvmpipe") and "perf-" in line:
                ips[int(line.split()[0], 16)] += 1
with open(f"{out}/ips.tsv", "w") as f:
    f.writelines(f"{ip:x}\t{n}\n" for ip, n in ips.most_common())
with open(f"/proc/{pid}/maps") as maps, open(f"/proc/{pid}/mem", "rb", 0) as mem:
    for line in maps:
        lo, hi = (int(x, 16) for x in line.split()[0].split("-"))
        if "x" in line.split()[1] and any(lo <= ip < hi for ip in ips):
            mem.seek(lo)
            with open(f"{out}/{lo:x}.bin", "wb") as f:
                f.write(mem.read(min(hi - lo, 64 << 20)))
