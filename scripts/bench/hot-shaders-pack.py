"""One line per sample of `perf script -F comm,tid,time,period,ip,sym,dso`: time period thread ip:dso:sym caller ip:dso:sym ..."""
import re
import sys

FRAME = re.compile(r"^\s+([0-9a-f]+) (.*) \((.*)\)$")
head, frames = None, []


def flush():
    if head and frames:
        print(head, *frames[:4], sep="\t")


for line in sys.stdin:
    line = line.rstrip("\n")
    if not line:
        flush()
        head, frames = None, []
    elif not line[0].isspace() or head is None:
        m = re.match(r"^\s*(.*?)\s+(\d+)\s+(\d+\.\d+):\s+(\d+)", line)
        if m:
            head = f"{m[3]}\t{m[4]}\t{re.sub(r'[-:]?[0-9]+$', '', m[1])}"
    else:
        m = FRAME.match(line)
        if m:
            frames.append(f"{m[1]}|{m[3].rsplit('/', 1)[-1]}|{m[2]}")
flush()
