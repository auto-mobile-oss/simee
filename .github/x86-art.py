#!/usr/bin/env python3
"""Settings of the guest's runtime (#4837), on simee's own x86-64 CPU. A look on one host, throwaway, never for main.

API 36 `default` ships its apps without compiled code (docs/android.md), so what they run is interpreted, or compiled in each process and then
translated there. Each arm is a first boot with 4 vCPUs, `adb root`, its setting, and the framework started again (`base` too), then 2 times 12 cold
starts of Settings and 2 times 12 of three apps in turn, each after one time to warm up, then emu's proportional set. 4 rounds by turns.
- speed: `cmd package compile -m speed -f` of the four packages started. Its time and the space it takes are reported.
- nojit: dalvik.vm.usejit=false. What the compiler in each process costs, and what its code gives.
- heap: heapstartsize 32m, heapminfree 8m, heapmaxfree 32m, for fewer collections during a start.
- usap: persist.device_config.runtime_native.usap_pool_enabled=true, processes forked ahead of a start.
RULE, before the run, geometric means against base: Settings and the three apps together at most 0.95 with the 95% interval under 1, and the framework's
start at most 1.05. An arm that meets it is measured again on two other hosts, with boots and memory, before anything is built. The rest are left out."""
import math, os, re, shutil, signal, statistics, subprocess, sys, time
from pathlib import Path
ADB = f"{os.environ['ANDROID_HOME']}/platform-tools/adb"; AVDS = Path(os.environ["ANDROID_AVD_HOME"]); OUT = Path("out"); OUT.mkdir(exist_ok=True)
ARMS = ["base", "speed", "nojit", "heap", "usap"]; ROUNDS = 4
PACKAGES = "com.android.settings com.android.deskclock com.android.dialer com.android.contacts"
SET = {"base": "true", "nojit": "setprop dalvik.vm.usejit false", "usap": "setprop persist.device_config.runtime_native.usap_pool_enabled true",
    "heap": "setprop dalvik.vm.heapstartsize 32m; setprop dalvik.vm.heapminfree 8m; setprop dalvik.vm.heapmaxfree 32m",
    "speed": f"df -k /data | tail -1; for p in {PACKAGES}; do cmd package compile -m speed -f $p; done; df -k /data | tail -1"}
LOOP = "i=0; while [ $i -lt 12 ]; do am force-stop com.android.settings; am start -W -a android.settings.SETTINGS > /dev/null; i=$((i+1)); done"

APPS = "for a in android.settings.SETTINGS android.intent.action.SHOW_ALARMS android.intent.action.DIAL"
MIXED = f"i=0; while [ $i -lt 4 ]; do {APPS}; do am kill-all; for p in com.android.settings com.android.deskclock com.android.dialer com.android.contacts; do am force-stop $p; done; am start -W -a $a; done; i=$((i+1)); done"

def boot(arm, n, count=False):
    shutil.rmtree(AVDS / "bench.avd", ignore_errors=True)
    subprocess.run(["cp", "-a", "--sparse=always", AVDS / "bench.new", AVDS / "bench.avd"], check=True)
    log = OUT / f"{arm}-{n}.log"; began = time.monotonic()
    env = {**os.environ, "EMU_X86_CPU": "soft", **({"EMU_X86_COUNT": "1"} if count else {})}
    with log.open("wb") as to:
        emu = subprocess.Popen(["bins/emu", "-avd", "bench", "-port", "5554", "-cores", "4", "-no-audio", "-verbose"], stdout=to, stderr=to, env=env)
    while b"emu: boot completed in" not in log.read_bytes():
        if emu.poll() is not None or time.monotonic() - began > 600:
            emu.kill(); sys.exit(f"SIZE {arm} {n} no boot " + log.read_text(errors="replace")[-1500:])
        time.sleep(0.1)
    took = time.monotonic() - began; time.sleep(20)
    def sh(what, most=300): return subprocess.run([ADB, "-s", "emulator-5554", "shell", what], check=True, timeout=most, capture_output=True, text=True).stdout.strip()
    subprocess.run([ADB, "-s", "emulator-5554", "root"], check=True, timeout=60); time.sleep(3)
    subprocess.run([ADB, "-s", "emulator-5554", "wait-for-device"], check=True, timeout=60); assert sh("id -u") == "0"
    t = time.monotonic(); said = sh(SET[arm], 900); set_s = time.monotonic() - t
    sh("stop; setprop sys.boot_completed 0; sleep 2"); t = time.monotonic(); sh("start")
    while sh("getprop sys.boot_completed") != "1":
        if time.monotonic() - t > 400: sys.exit(f"ART {arm} {n}: the framework didn't come back")
        time.sleep(0.5)
    again = time.monotonic() - t; time.sleep(20)
    if n == 0: print(f"ART FACTS {arm}: set in {set_s:.1f} s: {said!r}; " + sh("getprop | grep -E 'dalvik.vm.(usejit|heap|usap)|usap_pool'; echo usaps $(ps -A | grep -c usap); dumpsys package dexopt | grep -A3 -E '^ *\\[com.android.(settings|deskclock|dialer|contacts)\\]' | grep -E 'com.android|status'").replace("\n", " / "), flush=True)
    def two(loop, n):
        ms = []
        for _ in range(3):
            t = time.monotonic(); said = subprocess.run([ADB, "-s", "emulator-5554", "shell", loop], check=True, timeout=300, capture_output=True, text=True).stdout; ms.append((time.monotonic() - t) * 1000 / n)
        return statistics.mean(ms[1:]), said
    settings, _ = two(LOOP, 12); apps, said = two(MIXED, 12)
    assert said.count("Status: ok") == 12, said[-1500:]
    pss = int(re.search(r"(?m)^Pss: +(\d+)", Path(f"/proc/{emu.pid}/smaps_rollup").read_text()).group(1)) / 1024
    emu.send_signal(signal.SIGINT); emu.wait(90)
    row = (again, settings, apps, pss)
    print(f"ART {arm} round {n}: boot {took:.1f} s, framework {again:.1f} s, Settings {settings:.0f} ms, three apps {apps:.0f}, {pss:.0f} MiB", flush=True)
    if count:
        for m in re.findall(r"vcpu\d Counters \{ (.*?), refused", log.read_text(errors="replace"))[:4]: print(f"SIZE COUNT {arm}: {m}", flush=True)
        gone = sum(map(int, re.findall(r"evictions: (\d+)", log.read_text(errors="replace"))))
        print(f"SIZE COUNT {arm} evictions: {gone}", flush=True)
    return row

(AVDS / "bench.avd").rename(AVDS / "bench.new")
rows = {a: [] for a in ARMS}
for n in range(ROUNDS):
    k = n % len(ARMS)
    for a in (ARMS[k:] + ARMS[:k])[:: 1 if n % 2 == 0 else -1]: rows[a].append(boot(a, n))
def say(arm, what, logs, limit, sure=False):
    m, e = statistics.mean(logs), 3.182 * statistics.stdev(logs) / math.sqrt(len(logs))
    ok = limit is None or math.exp(m) <= limit and (not sure or m + e < 0)
    print(f"ART MEAN {arm} {what}: {math.exp(m):.4f} ({math.exp(m - e):.4f} to {math.exp(m + e):.4f}), limit {limit}{'' if ok else ' MISSED'}", flush=True)
    return ok
for a in ARMS[1:]:
    logs = lambda i: [math.log(x[i] / y[i]) for x, y in zip(rows[a], rows["base"])]
    both = [(x + y) / 2 for x, y in zip(logs(1), logs(2))]
    oks = [say(a, "Settings and apps", both, 0.95, True), say(a, "framework", logs(0), 1.05), say(a, "Settings", logs(1), None), say(a, "three apps", logs(2), None), say(a, "memory", logs(3), None)]
    print(f"ART VERDICT {a}:", "met, to be confirmed" if all(oks) else "missed", flush=True)
