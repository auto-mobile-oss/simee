"""One boot of guest-bench.sh: start QEMU as emu's software mode does, time the guest's markers, print a JSON line."""
import argparse
import json
import os
import subprocess
import sys
import time


def cpu_seconds(pid):
    """utime + stime of the whole process (every thread), in seconds."""
    with open(f"/proc/{pid}/stat") as f:
        fields = f.read().rsplit(")", 1)[1].split()
    return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--name", required=True)
    ap.add_argument("--qemu", required=True)
    ap.add_argument("--kernel", required=True)
    ap.add_argument("--initrd", required=True)
    ap.add_argument("--round", type=int, required=True)
    ap.add_argument("--window", type=float, required=True)
    ap.add_argument("--timeout", type=float, default=900)
    a = ap.parse_args()

    cmd = [
        a.qemu, "-accel", "tcg,thread=multi", "-cpu", "max,-erms,-fsrm,-fzrm,-fsrs,-fsrc",
        "-smp", "4", "-m", "1536", "-nodefaults", "-display", "none", "-no-reboot", "-serial", "stdio", "-monitor", "none",
        "-kernel", a.kernel, "-initrd", a.initrd,
        "-append", "console=ttyS0 quiet loglevel=3 nokaslr tsc=unstable",
    ]
    start = time.monotonic()
    p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    res = {"build": a.name, "round": a.round}
    cpu_at = {}
    try:
        for line in p.stdout:
            now = time.monotonic()
            if now - start > a.timeout:
                res["error"] = "timeout"
                break
            line = line.strip()
            if line.startswith("SIMEE-BOOT"):
                res["boot_s"] = round(now - start, 1)
                res["pcid_cpus"] = int(line.split()[1])
            elif line.startswith("SIMEE-") and line.endswith(("BEGIN", "END")):
                cpu_at[line] = (now, cpu_seconds(p.pid))
            elif line.startswith(("proc ", "thread ", "single ")):
                # "<mode> <round trips> <seconds> <round trips/s> ..." ; the working set is the order
                mode, _, _, rate = line.split()[:4]
                key = f"{mode}_{'ws128' if res.get(mode + '_seen') else 'ws0'}"
                res[mode + "_seen"] = True
                res[key] = round(float(rate))
            elif line.startswith("workers "):
                # "workers <n> passes <n> pages_checked <n> bad <n>"
                f = line.split()
                res["mmstress_passes"], res["mmstress_pages"], res["mmstress_bad"] = int(f[3]), int(f[5]), int(f[7])
            elif line == "SIMEE-DONE":
                break
    finally:
        p.kill()
        p.wait()
    for name in ("IDLE", "CHURN"):
        b, e = cpu_at.get(f"SIMEE-{name}-BEGIN"), cpu_at.get(f"SIMEE-{name}-END")
        if b and e:
            res[f"{name.lower()}_cores"] = round((e[1] - b[1]) / (e[0] - b[0]), 3)
    for k in [k for k in res if k.endswith("_seen")]:
        del res[k]
    print(json.dumps(res, sort_keys=True), flush=True)
    return 0 if "error" not in res else 1


sys.exit(main())
