#!/usr/bin/env python3
"""Where the time of a program's start goes on simee's own x86-64 CPU: throwaway (#4837), never for main."""
import os, re, signal, subprocess, sys, time
from pathlib import Path
ADB = f"{os.environ['ANDROID_HOME']}/platform-tools/adb"
OUT = Path("out"); OUT.mkdir(exist_ok=True)
STARTS = 600
LOOPS = {
    "true": f"i=0; while [ $i -lt {STARTS} ]; do /system/bin/true; i=$((i+1)); done",
    "fork": f"i=0; while [ $i -lt {STARTS} ]; do (:); i=$((i+1)); done",
}

def sh(*a, timeout=600):
    return subprocess.run([ADB, "-s", "emulator-5554", "shell", *a], capture_output=True, text=True, timeout=timeout, check=True).stdout

def boot(name, env, work):
    log = OUT / f"{name}.log"
    with log.open("wb") as to:
        emu = subprocess.Popen(["bins/emu", "-avd", "bench", "-port", "5554", "-cores", "4", "-no-audio", "-verbose"], stdout=to, stderr=to,
                               env={**os.environ, "EMU_X86_CPU": "soft", **env})
    began = time.monotonic()
    while b"emu: boot completed in" not in log.read_bytes():
        if emu.poll() is not None or time.monotonic() - began > 600:
            sys.exit(f"{name}: no boot\n" + log.read_text(errors="replace")[-3000:])
        time.sleep(0.2)
    print(f"{name}: booted in {time.monotonic() - began:.1f} s", flush=True)
    time.sleep(60)
    work(emu.pid)
    emu.send_signal(signal.SIGINT); emu.wait(90)
    return log.read_text(errors="replace")

def timed(what, n=STARTS):
    t = time.monotonic(); sh(LOOPS[what]); return (time.monotonic() - t) * 1000 / n

def perf(pid):
    for what in LOOPS:
        timed(what)
        print(f"TIME {what}: " + " ".join(f"{timed(what):.1f}" for _ in range(3)) + " ms each", flush=True)
        data = OUT / f"{what}.data"
        rec = subprocess.Popen(["sudo", "perf", "record", "-q", "-e", "cpu-clock", "-F", "999", "-g", "-p", str(pid), "-o", str(data)])
        time.sleep(1); each = timed(what)
        subprocess.run(["sudo", "pkill", "-INT", "-P", str(rec.pid)]); rec.wait(60)
        print(f"PERF {what}: {each:.1f} ms each while sampled", flush=True)
        for title, args in (("threads", ["--sort", "comm"]), ("symbols", ["--sort", "dso,symbol"])):
            text = subprocess.run(["sudo", "perf", "report", "-i", str(data), "--stdio", "--no-children", "-g", "none", "--percent-limit", "0.25", *args],
                                  capture_output=True, text=True).stdout
            for line in text.splitlines():
                if line.strip() and (not line.startswith("#") or "Samples" in line or "Event count" in line):
                    print(f"{what} {title}: {line[:190]}", flush=True)
    t = [];
    for _ in range(30):
        a = time.monotonic(); sh("echo"); t.append((time.monotonic() - a) * 1000)
    print(f"TIME adb echo: {sorted(t)[15]:.1f} ms", flush=True)

def total(text):
    line = re.findall(r"(?m)^emu: simee's own x86-64 CPU: (.*)$", text)[0]
    return line

if __name__ == "__main__":
    boot("perf", {}, perf)
    for name, n in (("idle", 0), ("true", 4)):
        text = boot(f"count-{name}", {"EMU_X86_COUNT": "1"}, lambda pid: print("COUNT each ms:", [round(timed("true"), 1) for _ in range(n)] if n else (time.sleep(120), "none")[1], flush=True))
        for part in total(text).split("; "):
            print(f"COUNT {name}: {part[:3000]}", flush=True)
