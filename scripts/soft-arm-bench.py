"""Runs a guest of scripts/soft-arm-bench.sh, one or several at once, pinned to some CPUs, and says
each phase's host CPU time: the process's and its stubs', read from /proc when the guest says the
phase begins and ends."""

import argparse
import os
import subprocess
import sys
import threading
import time

TICK = os.sysconf("SC_CLK_TCK")
LIMIT = 900


def stat(pid):
    """A process's parent, and its own and its reaped children's CPU seconds."""
    try:
        with open(f"/proc/{pid}/stat", "rb") as file:
            fields = file.read().rsplit(b")", 1)[1].split()
    except OSError:
        return None
    return int(fields[1]), sum(int(f) for f in fields[11:15]) / TICK


def cpu_seconds(root):
    seen = {int(p): stat(p) for p in os.listdir("/proc") if p.isdigit()}
    tree, grew = {root}, True
    while grew:
        more = {p for p, s in seen.items() if s and s[0] in tree and p not in tree}
        tree |= more
        grew = bool(more)
    return sum(seen[p][1] for p in tree if seen.get(p))


def guest(index, args, results):
    start = time.monotonic()
    proc = subprocess.Popen(
        ["taskset", "-c", args.cpus, *args.command],
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
    )
    killer = threading.Timer(LIMIT, proc.kill)
    killer.start()
    began, done = {}, False
    with open(f"{args.log}.{index}" if index else args.log, "wb") as log:
        for raw in proc.stdout:
            log.write(raw)
            line = raw.decode("utf-8", "replace").strip()
            words = line.split()
            if line.startswith("BENCH begin"):
                began[words[2]] = (time.monotonic(), cpu_seconds(proc.pid))
            elif line.startswith("BENCH end") and words[2] in began:
                wall, cpu = began[words[2]]
                took = time.monotonic() - wall
                used = cpu_seconds(proc.pid) - cpu
                results.append(f"HOST {words[2]} guest {index}: {used:.2f} CPU s in {took:.2f} s")
            elif line.startswith("BENCH done"):
                done = True
                results.append(f"HOST all guest {index}: {time.monotonic() - start:.1f} s with the boot")
            elif line.startswith("RESULT"):
                results.append(f"{line} guest {index}")
            elif line.startswith("emu: native user code:"):
                results_line = line
                began["native"] = results_line
    proc.wait()
    killer.cancel()
    if "native" in began:
        results.append(f"{began['native']} guest {index}")
    if not done:
        results.append(f"FAILED guest {index}: status {proc.returncode}")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--cpus", required=True)
    parser.add_argument("--guests", type=int, default=1)
    parser.add_argument("--log", required=True)
    parser.add_argument("command", nargs="+")
    args = parser.parse_args()
    results = []
    threads = [threading.Thread(target=guest, args=(i, args, results)) for i in range(args.guests)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    print("\n".join(results), flush=True)
    if any(r.startswith("FAILED") for r in results):
        with open(args.log, "rb") as log:
            sys.stdout.buffer.write(log.read()[-4000:])
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
