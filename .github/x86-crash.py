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
    "check": NATIVE | {"EMU_X86_CPU": "soft", "EMU_X86_CHECK": "20"},
    "kvm": NATIVE,
    "qemu": {"EMU_X86_BOARD": "qemu"},
    # Android's timeouts as the image has them. Every other arm has them ten times as long.
    "qemuplain": {"EMU_X86_BOARD": "qemu", "EMU_TIMEOUT_MULTIPLIER": "1"},
    "softplain": NATIVE | {"EMU_X86_CPU": "soft", "EMU_TIMEOUT_MULTIPLIER": "1"},
    "kvmplain": NATIVE | {"EMU_TIMEOUT_MULTIPLIER": "1"},
}
COMPLETED = b"emu: boot completed in"
# What makes the job fail: a guest that died, or that never got there.
DIED = []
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


def quota(percent):
    """1 ms, the least there is, of a period that makes it this share."""
    return f"1000 {100000 // percent}" if percent < 100 else "max 100000"


def slow_down(emu, percent):
    pid, tid = vcpu_thread(emu) or (0, 0)
    if not tid:
        return False
    if not SLOW.exists():
        subprocess.run(["sudo", "mkdir", str(SLOW)], check=True)
        root(SLOW / "cgroup.type", "threaded")
    root(SLOW / "cpu.max", quota(percent))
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


def boot(name, arm, after, then=None):
    kind, _, percent = arm.partition("@")
    log, logcat = OUT / f"{name}.log", OUT / f"{name}.logcat"
    cmd = ["./emu", "-avd", "crash", "-port", "5554", "-cores", "4", "-no-audio", "-verbose", "-show-kernel"]
    cmd += ["-logcat-output", str(logcat)] + (["-accel", "off"] if kind.startswith("qemu") else [])
    began = time.monotonic()
    with log.open("wb") as to:
        emu = subprocess.Popen(cmd, stdout=to, stderr=to, env={**os.environ, "EMU_TIMEOUT_MULTIPLIER": "100", **ARMS[kind]})
    slowed, took = not percent, None
    while time.monotonic() - began < 8000 and emu.poll() is None:
        slowed = slowed or slow_down(emu.pid, int(percent))
        said = log.read_bytes()
        if COMPLETED in said:
            took = round(time.monotonic() - began, 1)
            break
        if b"emu: guest fault" in said:
            break
        time.sleep(0.2)
    # Bootanimation ends about now, and what Android waits for in vain it says within a minute.
    time.sleep(after if took else 0)
    if took:
        adb("root")
        time.sleep(3)
        if then:
            then(emu.pid, kind, logcat)
        with (OUT / f"{name}.dropbox").open("wb") as to:
            adb("shell", "dumpsys dropbox --print | head -c 4000000", to=to, seconds=120)
        print("  ro.hw_timeout_multiplier=" + str(adb("shell", "getprop ro.hw_timeout_multiplier")).strip(), flush=True)
        for what in ("tombstones", "anr"):
            adb("pull", f"/data/{what}", str(OUT / f"{name}.{what}"), seconds=120)
        adb("shell", "sync")
    if percent and SLOW.exists():
        print("  " + " ".join((SLOW / "cpu.stat").read_text().split()), flush=True)
    ended = emu.poll()
    if ended is None:
        emu.send_signal(signal.SIGINT)
    try:
        emu.wait(90)
    except subprocess.TimeoutExpired:
        emu.kill()
        emu.wait()
    text = "".join(p.read_text(errors="replace") for p in (Path(f"{logcat}.1"), logcat, log) if p.exists())
    died = [m[:200] for m in re.findall(r"(?:thread '[^']*'.{0,30}panicked at.*\n.*|emu: guest fault.*|Kernel panic - not.*)", log.read_text(errors="replace"))]
    if ended is not None or emu.returncode not in (0, 130, -signal.SIGINT):
        died.append(f"emu ended by itself: {ended}, exit status {emu.returncode}")
    if not took:
        died.append("it never completed")
    if "first" in name and "Encryption policy of /data/misc set to" not in text:
        died.append("it was no first boot")
    checked, part = (sum(int(n) for n in re.findall(rf"\b{what}: (\d+)", text)) for what in ("checked", "checked_in_part"))
    print(f"{name}: {checked} runs of blocks compared, {part} of them in part", flush=True)
    by = [sum(int(n) for n in one) for one in zip(*(m.split(", ") for m in re.findall(r"\bin_part: \[([\d, ]+)\]", text)))]
    print(f"{name}: in part by reason: " + ", ".join(f"{n} {why}" for n, why in zip(by, ("repeated", "machine only", "shared memory", "too long"))), flush=True)
    if not checked:
        died.append("it compared nothing")
    DIED.extend(f"{name}: {d}" for d in died)
    seen = {
        "died": died,
        "destroyed mutex": len(re.findall(r"pthread_mutex_lock called on a destroyed mutex", text)),
        "fatal signals": [m[:160] for m in re.findall(r"F libc +: (Fatal signal .*)", text)],
        "anr": re.findall(r"ActivityManager: ANR in (\S+)", text),
        "java": [m[:160] for m in re.findall(r"AndroidRuntime: (?:\*\*\* )?(FATAL EXCEPTION.*)", text)],
        "servers": len(re.findall(r"Entered the Android system server!", text)),
        "kernel": [m[:160] for m in re.findall(r"(?m)^\[ *\d+\.\d+\] (.*(?:BUG:|Oops|Kernel panic|rcu.*stall|soft lockup|general protection|traps:|segfault).*)$", text)],
    }
    print(f"RESULT {json.dumps({'arm': arm, 'boot': name, 'completed': took, **seen})}", flush=True)


def lines_after(logcat, at):
    # emu starts a new file at 4 MB and keeps the last one.
    old, data = Path(f"{logcat}.1"), b""
    if logcat.stat().st_size < at and old.exists():
        data, at = old.read_bytes()[at:], 0
    with logcat.open("rb") as f:
        f.seek(at)
        return (data + f.read()).decode(errors="replace").splitlines()


def await_line(logcat, at, pattern, seconds):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        for line in lines_after(logcat, at):
            if found := re.search(pattern, line):
                return found
        time.sleep(0.05)
    return None


def stamp(line):
    h, m, s = re.match(r"\S+ (\d+):(\d+):([\d.]+)", line).groups()
    return int(h) * 3600 + int(m) * 60 + float(s)


def cycle(logcat, setting, look=False):
    """Starts the boot animation, ends it as SurfaceFlinger does, and says how long it took to go and whether it aborted.

    Times are the guest's, in seconds from the property that ends it."""
    at = logcat.stat().st_size
    adb("shell", "setprop service.bootanim.exit 0; setprop ctl.start bootanim")
    shown = await_line(logcat, at, r" (\d+) +\d+ D BootAnimation: BootAnimationShownTiming", 300)
    if not shown:
        print(f"CYCLE {json.dumps({**setting, 'failed': 'never shown'})}", flush=True)
        adb("shell", "setprop service.bootanim.exit 1")
        time.sleep(10)
        return None
    pid = shown[1]
    # Longer than the 4 s of a save that the animation's first frames may have set off.
    time.sleep(25)
    maps = adb("shell", f"grep -A1 -E 'libEGL|libGLES|bootanimation' /proc/{pid}/maps")
    # The threads it has as it ends, without a process of the sampler's own for each look but its sleep.
    sample = f"while [ -d /proc/{pid} ]; do read u _ < /proc/uptime; echo $u /proc/{pid}/task/*; sleep 0.2; done"
    adb("shell", f"log -t CRASH ending; setprop service.bootanim.exit 1" + (f"; {sample}" if look else ""), to=None if not look else (OUT / f"threads-{pid}.txt").open("wb"), seconds=120)
    await_line(logcat, at, rf"Service 'bootanim' \(pid {pid}\) (exited|received)", 180)
    time.sleep(1)
    seen, began = {}, None
    for line in lines_after(logcat, at):
        if " CRASH " in line and "ending" in line:
            began = stamp(line)
        if began is None:
            continue
        for what, pattern in (("stop", rf" {pid} +\d+ D BootAnimation: BootAnimationStopTiming"),
                              ("abort", rf" {pid} +\d+ F libc +: FORTIFY: .*destroyed mutex"),
                              ("gone", rf"Service 'bootanim' \(pid {pid}\) (exited|received)")):
            if re.search(pattern, line):
                seen[what] = round(stamp(line) - began, 3)
                if what == "gone":
                    seen["how"] = re.search(r"\) (.*?)( oneshot|$)", line)[1]
                if what == "abort":
                    address = int(re.search(r"\((0x[0-9a-f]+)\)", line)[1], 16)
                    seen["thread"] = int(line.split()[3])
                    for region in maps.splitlines():
                        m = re.match(r"([0-9a-f]+)-([0-9a-f]+) (\S+) ([0-9a-f]+) \S+ \d+ *(.*)", region)
                        if m and int(m[1], 16) <= address < int(m[2], 16):
                            seen["mutex"] = f"{m[5] or 'no name'} {m[3]}"
                    bases = [int(m[1], 16) for m in re.finditer(r"(?m)^([0-9a-f]+)-\S+ \S+ 0+ .*/libEGL\.so$", maps)]
                    if bases:
                        seen["from libEGL"] = hex(address - bases[0])
    print(f"CYCLE {json.dumps({**setting, **seen})}", flush=True)
    return "abort" in seen


def hogs(count):
    adb("shell", "pkill -9 -f [c]rash_hog")
    if count:
        adb("shell", f"for i in $(seq {count}); do nohup sh -c 'while :; do :; done' crash_hog < /dev/null > /dev/null 2>&1 & done")


def cycles(emu, kind, logcat):
    """Ends of the boot animation at several speeds, then at the one that aborts most, with and without libEGL's delayed save."""
    adb("pull", "/system/lib64/libEGL.so", str(OUT / "libEGL.so"))
    print("  " + adb("shell", "getprop ro.build.fingerprint; getprop ro.egl.blobcache.multifile").strip(), flush=True)
    settings = [(p, h) for p in ((5, 3) if kind == "kvm" else (100,)) for h in ((4, 8, 16) if kind == "kvm" else (8, 16, 24) if kind == "soft" else (16, 32, 48))]
    aborts = {}

    def at(percent, load):
        if kind == "kvm":
            if percent < 100 and not SLOW.exists():
                slow_down(emu, percent)
            if SLOW.exists():
                root(SLOW / "cpu.max", quota(percent))
        hogs(load)
        time.sleep(3)

    for percent, load in settings:
        at(percent, load)
        for n in range(6):
            got = cycle(logcat, {"arm": kind, "percent": percent, "hogs": load}, look=n == 5)
            time.sleep(2)
            aborts[percent, load] = aborts.get((percent, load), 0) + bool(got)
    percent, load = max(aborts, key=aborts.get)
    at(percent, load)
    print(f"  most aborts at {percent}% with {load}: {aborts}", flush=True)
    for n in range(24 if aborts[percent, load] else 0):
        multifile = "true" if n % 2 else ""
        adb("shell", f"setprop debug.egl.blobcache.multifile '{multifile}'")
        cycle(logcat, {"arm": kind, "percent": percent, "hogs": load, "multifile": bool(multifile)})
    hogs(0)


def main(arm, pairs):
    OUT.mkdir(exist_ok=True)
    avd = Path(os.environ["ANDROID_AVD_HOME"]) / "crash.avd"
    for n, each in [(n, e) for n in range(1, pairs + 1) for e in ("check",)]:
        for stale in (avd, avd.with_suffix(".ini")):
            shutil.rmtree(stale) if stale.is_dir() else stale.unlink(missing_ok=True)
        create = ["./emu", "-create-avd", "crash", "-sysdir", "system-images/android-36/default/x86_64", "-no-golden"]
        subprocess.run(create, check=True, stdout=subprocess.DEVNULL)
        boot(f"{each}-first-{n}", each, 75)


if __name__ == "__main__":
    main(sys.argv[1], int(sys.argv[2]))
    if DIED:
        sys.exit("\n".join(DIED))
