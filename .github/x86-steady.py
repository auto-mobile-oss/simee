#!/usr/bin/env python3
"""What an open app costs on simee's own x86-64 CPU in the steady state, and on KVM (#4837). A count, throwaway, never for main; it decides nothing.

One boot on each. Touches go through emu's display socket, so nothing starts in the guest for them. Loads: a Compose list and Settings scrolled up and
down, and Settings' first entry opened and closed again; idle beside them. 20 s to warm up, then 30 s are measured: frames and their times
(gfxinfo), emu's CPU time, blocks made and why, lookups; then 20 s under perf. Then the Java load."""
import json, math, os, re, shutil, signal, socket, threading, statistics, subprocess, sys, time
from pathlib import Path
ADB = f"{os.environ['ANDROID_HOME']}/platform-tools/adb"; AVDS = Path(os.environ["ANDROID_AVD_HOME"]); OUT = Path("out"); OUT.mkdir(exist_ok=True)
ARMS = ["base", "speed", "heap", "tell4k", "tellregion"]; ROUNDS = 4
TELL = {"tell4k": "4000", "tellregion": "1000000000"}
LIST = "dev.simee.composesample.plain"; SETTINGS = "com.android.settings"
OPEN = {"list": (LIST, f"am start -W -n {LIST}/dev.simee.composesample.MainActivity"), "settings": (SETTINGS, "am start -W -a android.settings.SETTINGS")}
SET = {"speed": f"for p in {LIST} {SETTINGS}; do cmd package compile -m speed -f $p; done",
    "heap": "setprop dalvik.vm.heapstartsize 32m; setprop dalvik.vm.heapminfree 8m; setprop dalvik.vm.heapmaxfree 32m"}
JAVA = "CLASSPATH=/data/local/tmp/classes.dex app_process /data/local/tmp Load"

def adb(*a, most=600): return subprocess.run([ADB, "-s", "emulator-5554", *a], check=True, timeout=most, capture_output=True, text=True).stdout.strip()
def sh(what, most=600): return adb("shell", what, most=most)
def cpu(pid):
    f = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split(); return (int(f[11]) + int(f[12])) / os.sysconf("SC_CLK_TCK")

def start(arm, n, env=()):
    shutil.rmtree(AVDS / "bench.avd", ignore_errors=True)
    subprocess.run(["cp", "-a", "--sparse=always", AVDS / "bench.new", AVDS / "bench.avd"], check=True)
    log = OUT / f"{arm}-{n}.log"; began = time.monotonic()
    env = {**os.environ, **dict(env), **({"EMU_X86_TELL": TELL[arm]} if arm in TELL else {})}
    with log.open("wb") as to:
        emu = subprocess.Popen(["bins/emu", "-avd", "bench", "-port", "5554", "-cores", "4", "-no-audio", "-verbose"], stdout=to, stderr=to, env=env)
    while b"emu: boot completed in" not in log.read_bytes():
        if emu.poll() is not None or time.monotonic() - began > 600:
            emu.kill(); sys.exit(f"RUN {arm} {n} no boot " + log.read_text(errors="replace")[-1500:])
        time.sleep(0.1)
    time.sleep(20)
    adb("install", "bins/plain.apk" if Path("bins/plain.apk").exists() else "bins/scroll.apk"); adb("push", "bins/classes.dex", "/data/local/tmp/classes.dex")
    adb("root"); time.sleep(3); adb("wait-for-device"); assert sh("id -u") == "0"
    said = sh(SET.get(arm, "true"), 900); assert arm != "speed" or said.count("Success") == 2, said
    sh("stop; setprop sys.boot_completed 0; sleep 2"); t = time.monotonic(); sh("start")
    while sh("getprop sys.boot_completed") != "1":
        if time.monotonic() - t > 400: sys.exit(f"RUN {arm} {n}: the framework didn't come back")
        time.sleep(0.5)
    time.sleep(30); sh("input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard")
    if n == 0:
        facts = sh(f"getprop | grep -E 'dalvik.vm.heap(start|min|max)'; dumpsys package dexopt | grep -A3 -E '^ *\\[({LIST}|{SETTINGS})\\]' | grep status; wm size")
        print(f"RUN FACTS {arm}: " + facts.replace("\n", " / "), flush=True)
    return emu, log

def java(): return [float(x) for x in re.findall(r"later passes\t([\d.]+)", sh(JAVA, 900))]
def opened(what):
    package, by = OPEN[what]; sh(f"am force-stop {package}"); said = sh(by); assert "Status: ok" in said, said; time.sleep(5)

def sampled(emu, name, work):
    data = OUT / f"{name}.data"
    rec = subprocess.Popen(["sudo", "perf", "record", "-q", "-e", "cpu-clock", "-F", "499", "-p", str(emu.pid), "-o", str(data)])
    time.sleep(1); work(); subprocess.run(["sudo", "pkill", "-INT", "-P", str(rec.pid)]); rec.wait(60)
    for title, sort, least in (("threads", "comm", "0.4"), ("dsos", "dso", "0.4"), ("symbols", "dso,symbol", "0.5")):
        text = subprocess.run(["sudo", "perf", "report", "-i", str(data), "--stdio", "--percent-limit", least, "--sort", sort], capture_output=True, text=True).stdout
        for line in text.splitlines():
            if line.strip() and (not line.startswith("#") or "Samples" in line): print(f"PROFILE {name} {title}: {line[:170].rstrip()}", flush=True)

class Touch:
    """emu's display socket: lines go in, and what it says is thrown away."""
    def __init__(self):
        self.s = socket.socket(socket.AF_UNIX); self.s.connect(str(AVDS / "bench.avd/simee/display.sock"))
        threading.Thread(target=self.drain, daemon=True).start()
    def drain(self):
        try:
            while self.s.recv(1 << 20): pass
        except OSError: pass
    def line(self, text): self.s.sendall(text.encode() + b"\n")
    def swipe(self, y0, y1):
        x = SIZE[0] // 2; t = time.monotonic(); self.line(f"touch {x} {y0} down")
        for i in range(1, 16):
            time.sleep(max(0, t + i / 60 - time.monotonic())); self.line(f"touch {x} {y0 + (y1 - y0) * i // 15} move")
        self.line(f"touch {x} {y1} up")
    def scroll(self, until):
        low, high, i = SIZE[1] * 78 // 100, SIZE[1] * 30 // 100, 0
        while time.monotonic() < until:
            t = time.monotonic(); self.swipe(*((low, high) if i // 4 % 2 == 0 else (high, low))); i += 1; time.sleep(max(0, t + 0.9 - time.monotonic()))
    def screens(self, until):
        while time.monotonic() < until:
            x, y = SIZE[0] // 2, SIZE[1] * 45 // 100; self.line(f"touch {x} {y} down"); time.sleep(0.05); self.line(f"touch {x} {y} up"); time.sleep(1.5); self.line("key BACK"); time.sleep(1.5)

def now(log):
    last, all_ = {}, {}
    for c, text in re.findall(r"(?m)^NOW (\d+) (.*)$", log.read_text(errors="replace")): last[c] = text
    for text in last.values():
        for part in text.split(";"): k, n = part.rsplit("=", 1); all_[k] = all_.get(k, 0) + int(n)
    return all_

subprocess.run(["true"]); (AVDS / "bench.avd").rename(AVDS / "bench.new")
for kind in ("soft", "kvm"):
    emu, log = start("base", 0 if kind == "soft" else 1, {"EMU_X86_CPU": "soft"}.items() if kind == "soft" else ()); SIZE = [int(x) for x in re.findall(r"(\d+)x(\d+)", sh("wm size"))[-1]]
    print(f"STEADY {kind}: " + " / ".join(l for l in log.read_text(errors="replace").splitlines() if "CPU" in l and "NOW" not in l)[:400], flush=True)
    touch = Touch(); idle = lambda until: time.sleep(max(0, until - time.monotonic()))
    for name, what, do in (("idle", None, idle), ("list", "list", touch.scroll), ("settings", "settings", touch.scroll), ("screens", "settings", touch.screens)):
        if what: opened(what)
        else: sh("input keyevent KEYCODE_HOME"); time.sleep(5)
        do(time.monotonic() + 20); time.sleep(2)
        if what: sh(f"dumpsys gfxinfo {OPEN[what][0]} reset"); time.sleep(2)
        c, a, t = cpu(emu.pid), now(log), time.monotonic(); do(t + 30); took, used, b = time.monotonic() - t, cpu(emu.pid) - c, now(log)
        text = f"STEADY {kind} {name}: {used / took:.2f} cores"; frames = 0
        if what:
            said = sh(f"dumpsys gfxinfo {OPEN[what][0]}"); (OUT / f"{kind}-{name}.txt").write_text(said)
            bins = [(int(x), int(y)) for x, y in re.findall(r"(\d+)ms=(\d+)", re.search(r"(?m)^HISTOGRAM: (.*)$", said)[1])]; frames = sum(y for _, y in bins)
            if frames:
                pct = lambda p: re.search(rf"{p}th percentile: (\d+)ms", said)[1]
                text += f"; {frames} frames in {took:.0f} s, mean {sum(x * y for x, y in bins) / frames:.1f} ms, p50 {pct(50)}, p90 {pct(90)}, p99 {pct(99)}, janky {re.search(r'Janky frames: .*?[(]([0-9.]+)%', said)[1]} %, {used * 1000 / frames:.1f} CPU ms a frame"
        print(text, flush=True)
        if kind == "soft":
            d = {k: b[k] - a.get(k, 0) for k in b}
            print(f"MADE {name} a second: " + ", ".join(f"{k} {v / took:.0f}" for k, v in d.items() if v), flush=True)
            if what: sampled(emu, name, lambda: do(time.monotonic() + 20))
        sh("input keyevent KEYCODE_HOME")
    for _ in range(3): print(f"STEADY {kind} java: " + " ".join(f"{x:.2f}" for x in java()), flush=True)
    emu.send_signal(signal.SIGINT); emu.wait(90)
