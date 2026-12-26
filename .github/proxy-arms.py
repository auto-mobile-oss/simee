#!/usr/bin/env python3
"""Is it only slowness that makes ART's proxy race hit more often on simee's own x86-64 CPU than on KVM?

  proxy-arms.py <turns>

Arms, by turns on one host, 4 vCPUs, 12 threads that make proxy classes and one that collects:
  soft  simee's own CPU
  slow  KVM, each vCPU's thread with a quota (10 ms periods) that makes it as slow as soft, in proxies a second
  hogs  KVM, with so many more busy guest processes that it is as slow as soft: threads lose their CPU inside the window
  kvm   KVM as it is

What a result means, written down before the first run. R is soft's crashes per proxy made, over the arm's:
  slow or hogs with R of 3 or less    a correct CPU this slow crashes about as often: slowness explains it
  slow and hogs both with R over 10   slowness doesn't explain it: the store order and the interrupt points of our CPU are next
  anything else                       open
If the 95% interval of R holds both 3 and 10, there are too few crashes and it is open whatever R is. An arm counts only if its
rate of proxies a second is within a third of soft's. Per collection instead of per proxy is reported beside it and decides nothing.
A crash is the collector's abort or a null pointer in VisitRoots; a round that ends early in another way is listed, not counted.
"""

import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

OUT = Path("out")
CGROUPS = Path("/sys/fs/cgroup")
ADB = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", "emulator-5554"]
KINDS = ["Two", "Long4", "None", "More", "Three"]
MAKERS, THREADS = 12, 13
SECONDS = {"soft": 600, "slow": 1200, "hogs": 960, "kvm": 480}
ORDER = [["soft", "slow", "kvm", "hogs"], ["kvm", "hogs", "soft", "slow"]]
CRASH = re.compile(r"GC tried to mark invalid reference (0x[0-9a-f]+)|#00 pc \w+ .*libart\.so \(.*ArtMethod::(VisitRoots)")
done = {arm: [] for arm in SECONDS}


def say(*what):
    print(*what, flush=True)


def root(path, text):
    subprocess.run(["sudo", "tee", str(path)], input=str(text), text=True, stdout=subprocess.DEVNULL, check=True)


def adb(*args):
    return subprocess.run([*ADB, *args], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace").stdout


def start(arm, turn):
    env = os.environ | {"EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64", "EMU_TIMEOUT_MULTIPLIER": "10"}
    if arm == "soft":
        env["EMU_X86_CPU"] = "soft"
    log = OUT / f"{arm}-{turn}.log"
    emu = subprocess.Popen(
        ["./emu", "-avd", "race", "-port", "5554", "-cores", "4", "-no-audio", "-verbose", "-show-kernel"],
        env=env, stdout=log.open("w"), stderr=subprocess.STDOUT,
    )
    for _ in range(900):
        text = log.read_text(errors="replace")
        if "emu: boot completed in" in text:
            break
        if emu.poll() is not None:
            sys.exit(f"emu ended\n{text[-2000:]}")
        time.sleep(1)
    else:
        sys.exit("no boot in 15 minutes")
    say("\n".join(re.findall(r"emu: (?:guest CPU|boot completed).*", text)))
    if ("simee's own x86-64 CPU, not KVM" in text) != (arm == "soft"):
        sys.exit("the wrong CPU")
    time.sleep(30)
    adb("push", "dex/classes.dex", "/data/local/tmp/race.dex")
    adb("logcat", "-G", "16M")
    return emu


def brake(emu, percent):
    """Each vCPU's thread, and no other, gets its share of a CPU."""
    root(CGROUPS / "cgroup.procs", emu.pid)
    held = 0
    for task in Path(f"/proc/{emu.pid}/task").iterdir():
        name = (task / "comm").read_text().strip()
        if not re.fullmatch(r"vcpu\d+", name):
            continue
        group = CGROUPS / f"race-{name}"
        if not group.exists():
            subprocess.run(["sudo", "mkdir", str(group)], check=True)
            root(group / "cgroup.type", "threaded")
        root(group / "cpu.max", f"{percent * 100} 10000")
        root(group / "cgroup.threads", task.name)
        held += 1
    if held != 4:
        sys.exit(f"{held} vCPU threads found, not 4")


def one(kind, seconds, name, hogs=0):
    """One run of the program: how long it ran, what it made by its last line, and how it ended."""
    adb("logcat", "-b", "all", "-c")
    logcat = OUT / f"{name}.logcat"
    log = subprocess.Popen([*ADB, "logcat", "-b", "all"], stdout=logcat.open("wb"), stderr=subprocess.DEVNULL)
    beside = None
    if hogs:
        spin = f"for i in $(seq {hogs}); do timeout {seconds * 4} sh -c 'while :; do :; done' simeehog & done; wait"
        beside = subprocess.Popen([*ADB, "shell", spin], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        time.sleep(3)
    text = adb(
        "shell",
        f"CLASSPATH=/data/local/tmp/race.dex timeout {seconds * 4} app_process /system/bin ProxyRace {kind} {MAKERS} {seconds}; echo EXIT $?",
    )
    if beside:
        adb("shell", "pkill -9 -f simeehog")
        beside.wait()
    code = re.search(r"^EXIT (\d+)", text, re.M)
    code = int(code[1]) if code else None
    # Aborted or SIGSEGV. A slow guest takes a while to write the dump, and one that comes late must not count for the next round.
    died, crash = code in (134, 139), None
    until = time.monotonic() + 60
    while died and not crash and time.monotonic() < until:
        time.sleep(1)
        crash = CRASH.search(logcat.read_text(errors="replace"))
    time.sleep(8)
    log.terminate()
    log.wait()
    (OUT / f"{name}.txt").write_text(text)
    at = re.findall(r"^(?:AT|DONE) \w+ ms=(\d+) proxies=(\d+) gcs=(\d+)", text, re.M)
    ms, proxies, gcs = map(int, at[-1]) if at else (0, 0, 0)
    got = {
        "kind": kind, "s": ms / 1000, "proxies": proxies, "gcs": gcs, "exit": code,
        "crash": (crash[1] or "null") if crash else None, "done": "\nDONE" in "\n" + text,
    }
    if not got["done"] and not crash:
        say(f"  ended early another way: {text[-300:]!r}")
    return got


def rate(rounds):
    return sum(r["proxies"] for r in rounds) / max(1, sum(r["s"] for r in rounds))


def calibrate(arm, emu, turn, target):
    """The quota in percent, or the number of hogs, that makes KVM as slow as soft was on this host."""
    setting = 20 if arm == "slow" else 52
    for n in range(3):
        if arm == "slow":
            brake(emu, setting)
        got = one("None", 25, f"{arm}-{turn}-try{n}", setting if arm == "hogs" else 0)
        say(f"  {arm} at {setting}: {rate([got]):.0f} proxies a second, soft made {target:.0f}", got["crash"] or "")
        if got["s"] < 10:
            continue
        by = target / rate([got])
        if arm == "slow":
            setting = min(90, max(10, round(setting * by)))
        else:
            share = min(0.9, max(0.05, THREADS / (THREADS + setting) * by))
            setting = round(THREADS / share - THREADS)
    if arm == "slow":
        brake(emu, setting)
    return setting


def main():
    OUT.mkdir(exist_ok=True)
    for turn in range(1, int(sys.argv[1]) + 1):
        for arm in ORDER[(turn - 1) % 2]:
            emu = start(arm, turn)
            setting = calibrate(arm, emu, turn, rate(done["soft"])) if arm in ("slow", "hogs") else 0
            say(f"== turn {turn} {arm} at {setting}")
            ran = n = 0
            while ran < SECONDS[arm]:
                began = time.monotonic()
                got = one(KINDS[n % 5], 90, f"{arm}-{turn}-{n}", setting if arm == "hogs" else 0)
                n += 1
                ran += time.monotonic() - began
                done[arm].append(got | {"turn": turn, "setting": setting})
                say(f"RACE {arm}", json.dumps(done[arm][-1]))
                if emu.poll() is not None:
                    sys.exit("emu ended")
            if arm == "slow":
                brake(emu, 100)
            emu.send_signal(2)
            try:
                emu.wait(120)
            except subprocess.TimeoutExpired:
                emu.kill()
                emu.wait()
    for arm, rounds in done.items():
        crashes = sum(r["crash"] is not None for r in rounds)
        made, gcs, s = (sum(r[k] for r in rounds) for k in ("proxies", "gcs", "s"))
        say(f"SUM {arm}: {len(rounds)} rounds, {crashes} crashes, {s:.0f} s, {made} proxies ({rate(rounds):.0f} a second), {gcs} collections")


main()
