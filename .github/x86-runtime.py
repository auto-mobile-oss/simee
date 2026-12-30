#!/usr/bin/env python3
"""What helps an app that is already open (#4837), on simee's own x86-64 CPU. A look on one host, throwaway, never for main.

simee's owner, 2026-12-30: runtime performance counts more than starts, and dropped experiments that may help it are tried again. Each arm is a first
boot of API 36 `default` with 4 vCPUs, a Compose list installed, `adb root`, the arm's setting and the framework started again (`base` too). Then:
- list: 3 times 12 pairs of swipes over the Compose list; settings: the same over Settings. The first of the 3 warms up and isn't counted. A frame's
  time is the mean of gfxinfo's histogram over the other two. Frames, p50, p90, janky frames and emu's CPU time a frame are reported.
- java: the last 5 of 12 passes of 4 loads (maps, sorting, arithmetic, garbage), the median of each, their geometric mean.
- starts: 8 cold starts of Settings, the first left out. memory: emu's proportional set at the end.
Arms: `speed` compiles both apps ahead (the Java load can't gain); `heap` is heapstartsize 32m, heapminfree 8m, heapmaxfree 32m; `tell4k` and
`tellregion` empty the vCPUs' jump caches after 4,000 retired blocks or a region's, not after 500. 4 rounds by turns.
RULE, before the run, geometric means against base. An arm goes on if the two apps' frame time together, or java, is at most 0.95 with its 95% interval
under 1, and the other of the two is at most 1.02, starts at most 1.10 and memory at most 1.05. It is then measured on two other hosts by the same
limits before anything is built. The rest are left out. Before it, `profile` samples one boot of `base` with perf in each load and counts blocks; that decides nothing."""
import math, os, re, shutil, signal, statistics, subprocess, sys, time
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
    env = {**os.environ, "EMU_X86_CPU": "soft", **dict(env), **({"EMU_X86_TELL": TELL[arm]} if arm in TELL else {})}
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

def scroll(pid, what):
    """One scroll of 12 pairs: frames, their mean time, p50, p90, janky in percent, and emu's CPU time in ms a frame."""
    package, _ = OPEN[what]
    x, low, high = SIZE[0] // 2, SIZE[1] * 78 // 100, SIZE[1] * 30 // 100
    sh(f"dumpsys gfxinfo {package} reset"); before = cpu(pid)
    sh(f"i=0; while [ $i -lt 12 ]; do input swipe {x} {low} {x} {high} 250; sleep 0.7; input swipe {x} {high} {x} {low} 250; sleep 0.7; i=$((i+1)); done")
    used = cpu(pid) - before; said = sh(f"dumpsys gfxinfo {package}")
    if "Total frames rendered" not in said: sys.exit(f"RUN {what}: no frames\n{said[-1500:]}")
    bins = [(int(a), int(b)) for a, b in re.findall(r"(\d+)ms=(\d+)", re.search(r"(?m)^HISTOGRAM: (.*)$", said)[1])]
    frames = sum(b for _, b in bins)
    if frames < 100: sys.exit(f"RUN {what}: only {frames} frames\n{said[:1500]}")
    pct = lambda p: int(re.search(rf"{p}th percentile: (\d+)ms", said)[1])
    return frames, sum(a * b for a, b in bins) / frames, pct(50), pct(90), float(re.search(r"Janky frames: \d+ \(([\d.]+)%", said)[1]), used * 1000 / frames

def java(): return [float(x) for x in re.findall(r"later passes\t([\d.]+)", sh(JAVA, 900))]
def opened(what):
    package, by = OPEN[what]; sh(f"am force-stop {package}"); said = sh(by); assert "Status: ok" in said, said; time.sleep(5)

def boot(arm, n):
    global SIZE
    emu, log = start(arm, n); SIZE = [int(x) for x in re.findall(r"(\d+)x(\d+)", sh("wm size"))[-1]]
    row, text = {}, []
    for what in OPEN:
        opened(what); runs = [scroll(emu.pid, what) for _ in range(3)][1:]
        f, mean, p50, p90, janky, each = (statistics.mean(x) for x in zip(*runs)); row[what] = mean; row[what + " cpu"] = each
        text.append(f"{what} {mean:.1f} ms a frame, {f:.0f} frames, p50 {p50:.0f}, p90 {p90:.0f}, janky {janky:.0f} %, {each:.0f} CPU ms a frame"); sh("input keyevent KEYCODE_HOME")
    loads = java(); assert len(loads) == 4, loads; row["java"] = statistics.geometric_mean(loads); text.append("java " + " ".join(f"{x:.1f}" for x in loads))
    ms = [int(re.search(r"TotalTime: (\d+)", sh(f"am force-stop {SETTINGS}; sleep 1; " + OPEN["settings"][1]))[1]) for _ in range(8)][1:]
    row["starts"] = statistics.mean(ms)
    row["memory"] = int(re.search(r"(?m)^Pss: +(\d+)", Path(f"/proc/{emu.pid}/smaps_rollup").read_text())[1]) / 1024
    emu.send_signal(signal.SIGINT); emu.wait(90)
    print(f"RUN {arm} round {n}: " + "; ".join(text) + f"; start {row['starts']:.0f} ms; {row['memory']:.0f} MiB", flush=True)
    return row

def sampled(emu, name, work):
    data = OUT / f"{name}.data"
    rec = subprocess.Popen(["sudo", "perf", "record", "-q", "-e", "cpu-clock", "-F", "499", "-p", str(emu.pid), "-o", str(data)])
    time.sleep(1); work(); subprocess.run(["sudo", "pkill", "-INT", "-P", str(rec.pid)]); rec.wait(60)
    for title, sort, least in (("threads", "comm", "0.4"), ("dsos", "dso", "0.4"), ("symbols", "dso,symbol", "0.5")):
        text = subprocess.run(["sudo", "perf", "report", "-i", str(data), "--stdio", "--percent-limit", least, "--sort", sort], capture_output=True, text=True).stdout
        for line in text.splitlines():
            if line.strip() and (not line.startswith("#") or "Samples" in line): print(f"PROFILE {name} {title}: {line[:170].rstrip()}", flush=True)

if not (AVDS / "bench.new").exists(): (AVDS / "bench.avd").rename(AVDS / "bench.new")
def during(what, work):
    """The guest's busiest threads over 20 s of the load."""
    top = subprocess.Popen([ADB, "-s", "emulator-5554", "shell", "top -H -b -q -n 2 -d 20 -m 22 -o %CPU,PID,CMD,CMDLINE -s 1"], stdout=subprocess.PIPE, text=True)
    work(); said = top.communicate(timeout=300)[0].strip().splitlines()
    for line in said[len(said) // 2:]: print(f"PROFILE {what} guest: {line[:150]}", flush=True)
if sys.argv[1:] == ["profile"]:
    emu, log = start("base", 99); SIZE = [int(x) for x in re.findall(r"(\d+)x(\d+)", sh("wm size"))[-1]]
    for what in OPEN:
        opened(what); scroll(emu.pid, what); t = time.monotonic(); c = cpu(emu.pid); print(f"PROFILE {what}: {scroll(emu.pid, what)}, {(cpu(emu.pid) - c) / (time.monotonic() - t):.2f} cores", flush=True)
        sampled(emu, what, lambda: scroll(emu.pid, what)); during(what, lambda: scroll(emu.pid, what)); sh("input keyevent KEYCODE_HOME")
    print(f"PROFILE java: {java()}", flush=True); sampled(emu, "java", java)
    emu.send_signal(signal.SIGINT); emu.wait(90)
    for what in ("idle", *OPEN, "java"):
        emu, log = start("base", what, {"EMU_X86_COUNT": "1"}.items()); t = time.monotonic()
        if what in OPEN:
            opened(what)
            for _ in range(4): scroll(emu.pid, what)
        elif what == "java":
            for _ in range(4): java()
        else: time.sleep(150)
        print(f"COUNT {what}: {time.monotonic() - t:.0f} s of it", flush=True)
        emu.send_signal(signal.SIGINT); emu.wait(90)
        for line in re.findall(r"(?m)^emu: simee's own x86-64 CPU: (.*)$", log.read_text(errors="replace")):
            for part in line.split("; "): print(f"COUNT {what}: {part[:3000]}", flush=True)
    sys.exit()
rows = {a: [] for a in ARMS}
for n in range(ROUNDS):
    k = n % len(ARMS)
    for a in (ARMS[k:] + ARMS[:k])[:: 1 if n % 2 == 0 else -1]: rows[a].append(boot(a, n))
def say(arm, what, logs, limit, sure=False):
    m, e = statistics.mean(logs), 3.182 * statistics.stdev(logs) / math.sqrt(len(logs))
    ok = math.exp(m) <= limit and (not sure or m + e < 0) if limit else True
    print(f"RUN MEAN {arm} {what}: {math.exp(m):.4f} ({math.exp(m - e):.4f} to {math.exp(m + e):.4f}), limit {limit}{'' if ok else ' MISSED'}", flush=True)
    return ok
for a in ARMS[1:]:
    logs = lambda key: [math.log(x[key] / y[key]) for x, y in zip(rows[a], rows["base"])]
    both = [(x + y) / 2 for x, y in zip(logs("list"), logs("settings"))]
    for key in ("list", "settings", "list cpu", "settings cpu"): say(a, key, logs(key), None)
    gain = [say(a, "frames", both, 0.95, True), say(a, "java", logs("java"), 0.95, True)]
    kept = [say(a, "frames kept", both, 1.02), say(a, "java kept", logs("java"), 1.02), say(a, "starts", logs("starts"), 1.10), say(a, "memory", logs("memory"), 1.05)]
    print(f"RUN VERDICT {a}:", "goes on, to be confirmed" if any(gain) and all(kept) else "missed", flush=True)
