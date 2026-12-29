#!/usr/bin/env python3
"""Throwaway (#5367): boots of API 36 without KVM, 4 vCPUs, by emu from main and by one that makes no block for each device access of a row.

The change failed its limit on 2026-12-26: a first boot at most 0.7% longer, and it was 1.18% in 8 rounds, a run that failed as easily with the arms'
names swapped (140 of 256). So the same limit again, with three times the rounds. RULE, before the run, judged once over both hosts together:
  the geometric mean over 24 pairs of changed over main is at most 1.007 for first boots. A failed boot of `changed` is a failure.
  Under 20 whole pairs: no verdict. If it fails, the change stays out for good.
Told beside it, without a say: the 95% interval, and the CPU time of emu."""
import json, math, os, re, resource, shutil, signal, statistics, subprocess, sys, time
from pathlib import Path
AVD = Path(os.environ.get("ANDROID_AVD_HOME", ".")); OUT = Path("out")

def boot(emu, name):
    shutil.rmtree(AVD / "bench.avd", ignore_errors=True)
    subprocess.run(["cp", "-R", "--sparse=always", AVD / "bench.virgin", AVD / "bench.avd"], check=True)
    subprocess.run(["sync"]); time.sleep(5)
    log = OUT / f"{name}.log"; cmd = [emu, "-accel", "off", "-avd", "bench", "-port", "5554", "-cores", "4", "-memory", "2048", "-no-window", "-no-audio", "-no-boot-anim", "-verbose"]
    began = time.monotonic()
    with open(log, "wb") as to: p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=to, stderr=to, env={**os.environ, "EMU_TIMEOUT_MULTIPLIER": "10"})
    took = cpu = None
    while time.monotonic() - began < 900 and p.poll() is None:
        if b"emu: boot completed in" in log.read_bytes():
            took = time.monotonic() - began; f = Path(f"/proc/{p.pid}/stat").read_text().rsplit(")", 1)[1].split(); cpu = (int(f[11]) + int(f[12])) / 100; break
        time.sleep(0.1)
    if p.poll() is None:
        p.send_signal(signal.SIGINT)
        try: p.wait(120)
        except subprocess.TimeoutExpired: p.kill(); p.wait()
    return took, cpu

def judge(rows):
    pairs = [r for r in rows if r["main"][0] and r["changed"][0]]
    if any(not r["changed"][0] for r in rows): return "FAILED: a boot of the change failed"
    for n, what in enumerate(("time", "CPU time")):
        logs = [math.log(r["changed"][n] / r["main"][n]) for r in pairs]; mean = statistics.mean(logs); wide = 2.07 * statistics.stdev(logs) / math.sqrt(len(logs))
        print(f"BOOTS {what}: {math.exp(mean):.4f} ({math.exp(mean - wide):.4f} to {math.exp(mean + wide):.4f}), {len(pairs)} pairs, medians {statistics.median(r['main'][n] for r in pairs):.1f} and {statistics.median(r['changed'][n] for r in pairs):.1f} s")
        if not n: ratio = math.exp(mean)
    return "NO VERDICT" if len(pairs) < 20 else "MET" if ratio <= 1.007 else "FAILED"

if sys.argv[1] == "run":
    OUT.mkdir(exist_ok=True); host = int(sys.argv[2]); rows = []
    for n in range(12):
        row = {}
        for arm in ("main", "changed")[:: 1 if (n + host) % 2 else -1]: row[arm] = boot(f"bin/{arm}", f"{n}-{arm}")
        rows.append(row); (OUT / "rows.json").write_text(json.dumps(rows)); print("BOOTS round", n, json.dumps(row), flush=True)
    print("BOOTS this host alone, doesn't count:"); print("BOOTS", judge(rows))
else: print("BOOTS VERDICT", judge([r for f in sys.argv[2:] for r in json.loads(Path(f).read_text())]))
