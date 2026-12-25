#!/usr/bin/env python3
"""First and second boots of API 36 in one arm of `.github/workflows/x86-crash.yml`, and what crashed in them.

  x86-crash.py <arm> <pairs>

An arm is soft, interpreter, check, qemu or kvm. `kvm@12` gives the vCPU's thread, and no other, 12% of a CPU.
"""

import json
import os
import re
import shutil
import signal
import subprocess
import sys
import time
from pathlib import Path

NATIVE = {"EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64"}
ARMS = {
    "soft": NATIVE | {"EMU_X86_CPU": "soft"},
    "interpreter": NATIVE | {"EMU_X86_CPU": "interpreter"},
    "check": NATIVE | {"EMU_X86_CPU": "soft", "EMU_X86_CHECK": "1"},
    "kvm": NATIVE,
    "qemu": {"EMU_X86_BOARD": "qemu"},
}
COMPLETED = b"emu: boot completed in"
SLOW = Path("/sys/fs/cgroup/slow")
OUT = Path("out")


def root(path, text):
    subprocess.run(["sudo", "tee", str(path)], input=str(text), text=True, stdout=subprocess.DEVNULL, check=True)


def children(pid):
    found = [pid]
    for p in found:
        for task in Path(f"/proc/{p}/task").glob("*/children"):
            found += [int(c) for c in task.read_text().split()]
    return found


def vcpu_thread(emu):
    """The vCPU's thread: `vcpu0` in emu; in QEMU, whose threads have no names, the one that has run the longest."""
    best = (0, 0, 0)
    for pid in children(emu):
        for task in Path(f"/proc/{pid}/task").iterdir():
            name, fields = (task / "comm").read_text().strip(), (task / "stat").read_text().rsplit(")", 1)[1].split()
            if name == "vcpu0":
                return pid, int(task.name)
            if "qemu" in (Path(f"/proc/{pid}/comm")).read_text():
                best = max(best, (int(fields[11]) + int(fields[12]), pid, int(task.name)))
    return best[1:] if best[0] > 100 else None


def slow_down(emu, percent):
    pid, tid = vcpu_thread(emu) or (0, 0)
    if not tid:
        return False
    if not SLOW.exists():
        subprocess.run(["sudo", "mkdir", str(SLOW)], check=True)
        root(SLOW / "cgroup.type", "threaded")
    root(SLOW / "cpu.max", f"{percent * 100} 10000")
    root("/sys/fs/cgroup/cgroup.procs", pid)
    root(SLOW / "cgroup.threads", tid)
    print(f"  thread {tid} of {pid} has {percent}% of a CPU", flush=True)
    return True


def adb(*args, to=None, seconds=60):
    cmd = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", "emulator-5554", *args]
    try:
        return subprocess.run(cmd, timeout=seconds, stdout=to or subprocess.PIPE, stderr=subprocess.STDOUT, text=to is None).stdout
    except subprocess.TimeoutExpired:
        return "timed out"


def boot(name, arm, after):
    kind, _, percent = arm.partition("@")
    log, logcat = OUT / f"{name}.log", OUT / f"{name}.logcat"
    cmd = ["./emu", "-avd", "crash", "-port", "5554", "-cores", "1", "-no-audio", "-verbose", "-show-kernel"]
    cmd += ["-logcat-output", str(logcat)] + (["-accel", "off"] if kind == "qemu" else [])
    began = time.monotonic()
    with log.open("wb") as to:
        emu = subprocess.Popen(cmd, stdout=to, stderr=to, env={**os.environ, **ARMS[kind]})
    slowed, took = not percent, None
    while time.monotonic() - began < 1500 and emu.poll() is None:
        slowed = slowed or slow_down(emu.pid, int(percent))
        if COMPLETED in log.read_bytes():
            took = round(time.monotonic() - began, 1)
            break
        time.sleep(0.2)
    # Bootanimation ends about now, and what Android waits for in vain it says within a minute.
    time.sleep(after if took else 0)
    if took:
        adb("root")
        time.sleep(3)
        with (OUT / f"{name}.dropbox").open("wb") as to:
            adb("shell", "dumpsys dropbox --print | head -c 4000000", to=to, seconds=120)
        for what in ("tombstones", "anr"):
            adb("pull", f"/data/{what}", str(OUT / f"{name}.{what}"), seconds=120)
        adb("shell", "sync")
    if percent and SLOW.exists():
        print("  " + " ".join((SLOW / "cpu.stat").read_text().split()), flush=True)
    if emu.poll() is None:
        emu.send_signal(signal.SIGINT)
    try:
        emu.wait(90)
    except subprocess.TimeoutExpired:
        emu.kill()
        emu.wait()
    text = (logcat.read_text(errors="replace") if logcat.exists() else "") + log.read_text(errors="replace")
    seen = {
        "destroyed mutex": len(re.findall(r"pthread_mutex_lock called on a destroyed mutex", text)),
        "fatal signals": [m[:160] for m in re.findall(r"F libc +: (Fatal signal .*)", text)],
        "anr": re.findall(r"ActivityManager: ANR in (\S+)", text),
        "java": [m[:160] for m in re.findall(r"AndroidRuntime: (?:\*\*\* )?(FATAL EXCEPTION.*)", text)],
        "servers": len(re.findall(r"Entered the Android system server!", text)),
        "kernel": [m[:160] for m in re.findall(r"(?m)^\[ *\d+\.\d+\] (.*(?:BUG:|Oops|Kernel panic|rcu.*stall|soft lockup|general protection|traps:|segfault).*)$", text)],
    }
    print(f"RESULT {json.dumps({'arm': arm, 'boot': name, 'completed': took, **seen})}", flush=True)


def main(arm, pairs):
    OUT.mkdir(exist_ok=True)
    avd = Path(os.environ["ANDROID_AVD_HOME"]) / "crash.avd"
    for n in range(1, pairs + 1):
        for stale in (avd, avd.with_suffix(".ini")):
            shutil.rmtree(stale) if stale.is_dir() else stale.unlink(missing_ok=True)
        create = ["./emu", "-create-avd", "crash", "-sysdir", "system-images/android-36/default/x86_64", "-no-golden"]
        subprocess.run(create, check=True, stdout=subprocess.DEVNULL)
        for which in ("first", "second"):
            boot(f"{arm.replace('@', '-')}-{which}-{n}", arm, 75)


if __name__ == "__main__":
    main(sys.argv[1], int(sys.argv[2]))
