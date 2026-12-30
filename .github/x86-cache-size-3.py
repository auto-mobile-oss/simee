#!/usr/bin/env python3
"""The code cache's size (#4837): 384 and 768 MiB against 512, the default since simee#6201. Throwaway, never for main.

First boots of API 36 with 4 vCPUs, then 2 times 12 cold starts of Settings, 2 times 12 of three apps in turn, 2 times 15 pairs of swipes and 2 times
200 of `true`, each after one time to warm up, then emu's proportional set. 5 rounds by turns, on two hosts.
RULE, before the run, on EACH host, geometric means against 512. simee's owner chose 512, so an arm that meets its limits is only put to the owner:
- 384, for its memory: memory at most 0.95; Settings and the three apps together at most 1.02; boots, swipes and `true` at most 1.02.
- 768, for its speed: Settings and the three apps together at most 0.95, with the 95% interval under 1; boots, swipes and `true` at most 1.01. Its
  memory has no limit and is reported.
An arm that misses one limit on one host is left out."""
import math, os, re, shutil, signal, statistics, subprocess, sys, time
from pathlib import Path
ADB = f"{os.environ['ANDROID_HOME']}/platform-tools/adb"; AVDS = Path(os.environ["ANDROID_AVD_HOME"]); OUT = Path("out"); OUT.mkdir(exist_ok=True)
ARMS = ["512", "384", "768"]; ROUNDS = 5
LOOP = "i=0; while [ $i -lt 12 ]; do am force-stop com.android.settings; am start -W -a android.settings.SETTINGS > /dev/null; i=$((i+1)); done"

APPS = "for a in android.settings.SETTINGS android.intent.action.SHOW_ALARMS android.intent.action.DIAL"
MIXED = f"i=0; while [ $i -lt 4 ]; do {APPS}; do am kill-all; for p in com.android.settings com.android.deskclock com.android.dialer com.android.contacts; do am force-stop $p; done; am start -W -a $a; done; i=$((i+1)); done"

def boot(arm, n, count=False):
    shutil.rmtree(AVDS / "bench.avd", ignore_errors=True)
    subprocess.run(["cp", "-a", "--sparse=always", AVDS / "bench.new", AVDS / "bench.avd"], check=True)
    log = OUT / f"{arm}-{n}.log"; began = time.monotonic()
    env = {**os.environ, "EMU_X86_CPU": "soft", "EMU_X86_CODE_CACHE_MB": arm, **({"EMU_X86_COUNT": "1"} if count else {})}
    with log.open("wb") as to:
        emu = subprocess.Popen(["bins/emu", "-avd", "bench", "-port", "5554", "-cores", "4", "-no-audio", "-verbose"], stdout=to, stderr=to, env=env)
    while b"emu: boot completed in" not in log.read_bytes():
        if emu.poll() is not None or time.monotonic() - began > 600:
            emu.kill(); sys.exit(f"SIZE {arm} {n} no boot " + log.read_text(errors="replace")[-1500:])
        time.sleep(0.1)
    took = time.monotonic() - began; time.sleep(20)
    def two(loop, n):
        ms = []
        for _ in range(3):
            t = time.monotonic(); said = subprocess.run([ADB, "-s", "emulator-5554", "shell", loop], check=True, timeout=300, capture_output=True, text=True).stdout; ms.append((time.monotonic() - t) * 1000 / n)
        return statistics.mean(ms[1:]), said
    settings, _ = two(LOOP, 12); apps, said = two(MIXED, 12)
    assert said.count("Status: ok") == 12, said[-1500:]
    swipes, _ = two("i=0; while [ $i -lt 15 ]; do input swipe 600 900 100 900 200; input swipe 100 900 600 900 200; i=$((i+1)); done", 15)
    true, _ = two("i=0; while [ $i -lt 200 ]; do /system/bin/true; i=$((i+1)); done", 200)
    pss = int(re.search(r"(?m)^Pss: +(\d+)", Path(f"/proc/{emu.pid}/smaps_rollup").read_text()).group(1)) / 1024
    emu.send_signal(signal.SIGINT); emu.wait(90)
    row = (took, settings, apps, swipes, true, pss)
    print(f"SIZE {arm} round {n}: boot {took:.1f} s, Settings {settings:.0f} ms, three apps {apps:.0f}, swipes {swipes:.0f}, true {true:.1f}, {pss:.0f} MiB", flush=True)
    if count:
        for m in re.findall(r"vcpu\d Counters \{ (.*?), refused", log.read_text(errors="replace"))[:4]: print(f"SIZE COUNT {arm}: {m}", flush=True)
        gone = sum(map(int, re.findall(r"evictions: (\d+)", log.read_text(errors="replace"))))
        print(f"SIZE COUNT {arm} evictions: {gone}", flush=True)
    return row

(AVDS / "bench.avd").rename(AVDS / "bench.new")
rows = {a: [] for a in ARMS}
for n in range(ROUNDS):
    k = n % 3
    for a in (ARMS[k:] + ARMS[:k])[:: 1 if n % 2 == 0 else -1]: rows[a].append(boot(a, n))
def say(arm, what, logs, limit, sure=False):
    m, e = statistics.mean(logs), 2.776 * statistics.stdev(logs) / math.sqrt(len(logs))
    ok = limit is None or math.exp(m) <= limit and (not sure or m + e < 0)
    print(f"SIZE MEAN {arm} {what}: {math.exp(m):.4f} ({math.exp(m - e):.4f} to {math.exp(m + e):.4f}), limit {limit}{'' if ok else ' MISSED'}", flush=True)
    return ok
for a, both_most, sure, rest, memory in (("384", 1.02, False, 1.02, 0.95), ("768", 0.95, True, 1.01, None)):
    logs = lambda i: [math.log(x[i] / y[i]) for x, y in zip(rows[a], rows["512"])]
    both = [(x + y) / 2 for x, y in zip(logs(1), logs(2))]
    oks = [say(a, "Settings and apps", both, both_most, sure)] + [say(a, what, logs(i), limit) for i, what, limit in ((0, "boots", rest), (1, "Settings", None), (2, "three apps", None), (3, "swipes", rest), (4, "true", rest), (5, "memory", memory))]
    print(f"SIZE VERDICT {a}:", "met on this host" if all(oks) else "missed", flush=True)
