#!/usr/bin/env python3
"""How often a shared block's runs should ask for a block of the address's own (#4837): throwaway, never for main.

EMU_X86_SHARED=N: one run in N asks; 0 shares nothing. First boots of API 36 with 1 vCPU, then 100 starts of `true`, six rounds with the
order turning. Run 52581500464 had 512 at 0.997 for boots and 0.655 for starts, on a noisy EPYC 9V74, 3 rounds; two runs of 2026-12-26 had boots
7 to 16% slower. RULE, before the run: a number goes on if on each of two AMD machines first boots take at most 1.02 of 0's time (geometric mean
of the rounds) and starts at most 0.75. If none does, sharing stays left out, whatever the first run said."""
import math, os, shutil, signal, statistics, subprocess, sys, time
from pathlib import Path
ADB = f"{os.environ['ANDROID_HOME']}/platform-tools/adb"; AVDS = Path(os.environ["ANDROID_AVD_HOME"]); OUT = Path("out"); OUT.mkdir(exist_ok=True)
ARMS = ["0", "512", "4096"]; ROUNDS = 6
LOOP = "i=0; while [ $i -lt 50 ]; do /system/bin/true; i=$((i+1)); done"

def boot(arm, n):
    shutil.rmtree(AVDS / "bench.avd", ignore_errors=True)
    subprocess.run(["cp", "-a", "--sparse=always", AVDS / "bench.new", AVDS / "bench.avd"], check=True)
    log = OUT / f"{arm}-{n}.log"; began = time.monotonic()
    with log.open("wb") as to:
        emu = subprocess.Popen(["bins/emu", "-avd", "bench", "-port", "5554", "-cores", "1", "-no-audio", "-verbose"], stdout=to, stderr=to,
              env={**os.environ, "EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64", "EMU_X86_CPU": "soft", "EMU_X86_SHARED": arm})
    while b"emu: boot completed in" not in log.read_bytes():
        if emu.poll() is not None or time.monotonic() - began > 600:
            emu.kill(); print(f"SHARE {arm} {n} no boot", log.read_text(errors="replace")[-1500:], flush=True); return None
        time.sleep(0.1)
    took = time.monotonic() - began; time.sleep(20)
    each = []
    for _ in range(3):
        t = time.monotonic(); subprocess.run([ADB, "-s", "emulator-5554", "shell", LOOP], check=True, timeout=300); each.append((time.monotonic() - t) * 20)
    emu.send_signal(signal.SIGINT); emu.wait(90)
    row = (took, statistics.median(each[1:]))
    print(f"SHARE {arm} round {n}: boot {row[0]:.1f} s, a start {row[1]:.1f} ms", flush=True)
    return row

(AVDS / "bench.avd").rename(AVDS / "bench.new")
rows = {a: [] for a in ARMS}
for n in range(ROUNDS):
    for a in (ARMS[n % 3:] + ARMS[:n % 3])[:: 1 if n < 3 else -1]:
        rows[a].append(boot(a, n))
if any(r is None for v in rows.values() for r in v):
    sys.exit("SHARE no verdict: a boot is missing")
for a in ARMS[1:]:
    boots, starts = (math.exp(statistics.mean(math.log(x[i] / y[i]) for x, y in zip(rows[a], rows["0"]))) for i in (0, 1))
    print(f"SHARE VERDICT {a}: boots {boots:.3f} (limit 1.02), starts {starts:.3f} (limit 0.75): {'goes on' if boots <= 1.02 and starts <= 0.75 else 'no'}", flush=True)
