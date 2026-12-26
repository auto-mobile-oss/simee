#!/usr/bin/env python3
"""The jobs of .github/workflows/x86-soft-images.yml.

  An image can end in `*N`: N first boots, each from an AVD of its own, and nothing after them.
  plan   .github/x86-soft-images.txt as job outputs: a job a line, `<soft|kvm> <api>:<tag>[:<cores>x<MB>]...`
  run    one job, $RUN: each image from a fresh AVD, booted twice; a failed image once more from a new AVD
"""

import json
import os
import re
import signal
import subprocess
import sys
import time
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
PORT = "5554"
SOFT_LINE = "guest CPU is simee's own x86-64 CPU"
LATE = 90
LIMIT = {"soft": 1200, "kvm": 300}
FIELDS = "image shape cpu try boot result boot_s emu_s drawn settings late renderer kernels system_servers ages crashes tombstones dropped aborts anrs faults fatal mib note".split()


def plan():
    lines = [l.split() for l in (HERE / "x86-soft-images.txt").read_text().splitlines() if l.strip() and l[0] != "#"]
    jobs = [{"cpu": l[0], "images": l[1:], "name": l[0] + "-" + re.sub(r"[^\w.-]", "-", l[1])} for l in lines]
    for n, j in enumerate(jobs):
        j["name"] += f"-{n}"
    assert len({j["name"] for j in jobs}) == len(jobs) and all(j["cpu"] in LIMIT for j in jobs)
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        out.write(f"jobs={json.dumps(jobs)}\n")
    print(json.dumps(jobs, indent=1))


def text(path):
    return path.read_bytes().decode("utf-8", "replace") if path.exists() else ""


def adb(*args, limit=60, out=None):
    cmd = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", f"emulator-{PORT}", *args]
    try:
        got = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT if out is None else subprocess.DEVNULL, timeout=limit).stdout
    except subprocess.TimeoutExpired as e:
        got = (e.stdout or b"") + (b"" if out else b"\n(adb: timed out)\n")
    if out is not None:
        out.write_bytes(got)
    return got.decode("utf-8", "replace")


def shot(path):
    adb("exec-out", "screencap -p 2>/dev/null", out=path)
    if not path.stat().st_size:
        adb("emu", "screenshot", str(path.resolve()))
    ok = subprocess.run([sys.executable, "-I", "scripts/ci/png-drawn.py", str(path), "10000"], capture_output=True)
    return ok.returncode == 0


def boot(emu, cpu, avd, once, d):
    d.mkdir(parents=True)
    log, logcat = d / "log", d / "logcat"
    cmd = [emu, "-avd", avd, "-port", PORT, "-profile", "full", "-no-audio", "-verbose", "-show-kernel", "-logcat-output", str(logcat)]
    if cpu == "kvm":
        cmd += ["-accel", "on"]
    row = {"result": "?", "boot_s": "-", "emu_s": "-", "drawn": "no", "settings": "-", "late": "-", "note": ""}
    start = time.monotonic()
    with open(log, "wb") as f:
        p = subprocess.Popen(cmd, stdout=f, stderr=f)
    # `-logcat-output` stays empty on a user build (TV, Wear, Play Store): adb's own logcat has those too.
    adb_cat = d / "adb-logcat"
    follow = f'while :; do timeout 1800 "$ANDROID_HOME/platform-tools/adb" -s emulator-{PORT} logcat -b all -v threadtime; sleep 2; done'
    with open(adb_cat, "wb") as f:
        reader = subprocess.Popen(["bash", "-c", follow], stdout=f, stderr=subprocess.DEVNULL, start_new_session=True)
    while True:
        took = time.monotonic() - start
        if m := re.search(r"emu: boot completed in ([\d.]+)s", text(log)):
            row["boot_s"], row["emu_s"] = f"{took:.1f}", m[1]
            break
        if p.poll() is not None:
            row["note"] = f"emu exited with {p.returncode}: " + (text(log).strip().splitlines() or [""])[-1][:300]
            break
        if took > LIMIT[cpu]:
            row["note"] = f"no boot in {LIMIT[cpu]} s"
            break
        time.sleep(1)
    alive = p.poll() is None
    if alive:
        try:
            maps = Path(f"/proc/{p.pid}/maps").read_text()
            fds = [os.readlink(f"/proc/{p.pid}/fd/{n}") for n in os.listdir(f"/proc/{p.pid}/fd")]
        except OSError as e:
            maps, fds = str(e), []
        # A mapping made while the file is read can hide another: lavapipe's threads tell too.
        threads = subprocess.run(["ps", "-L", "-o", "comm=", "-p", str(p.pid)], capture_output=True, text=True).stdout
        maps += "/libvulkan_lvp.so\n" if "llvmpipe" in threads else ""
        libs = sorted(set(re.findall(r"/([^/\s]*(?:vulkan_lvp\.so|swiftshader)[^/\s]*?)(?=[-\s\d]|$)", maps)))
        row["renderer"] = "lavapipe" if any("lvp" in l for l in libs) and len(libs) == 1 else ",".join(libs) or "none"
        (d / "process.txt").write_text(f"{libs}\nkvm fds: {[f for f in fds if 'kvm' in f]}\n")
        if cpu == "soft" and any("kvm" in f for f in fds):
            row["note"] += " KVM IS OPEN"
    if row["boot_s"] != "-":
        time.sleep(30)
        for _ in range(12):
            if shot(d / "screen.png"):
                row["drawn"] = "yes"
                break
            time.sleep(8)
        (d / "settings.txt").write_text(adb("shell", "am start -W -a android.settings.SETTINGS", limit=120))
        time.sleep(15)
        row["settings"] = "yes" if shot(d / "settings.png") else "no"
        if once:
            time.sleep(15)
    if row["boot_s"] != "-" and not once:
        # Later, back at the launcher: what a slow image shows once it has settled.
        adb("shell", "input keyevent KEYCODE_HOME")
        time.sleep(LATE)
        row["late"] = "yes" if shot(d / "late.png") else "no"
    if alive:
        (d / "state.txt").write_text(
            adb("shell", "uptime; getprop; ps -A -o PID,PPID,ETIME,TIME,NAME; ls -l /data/anr; dmesg | tail -300", limit=90)
        )
        (d / "dropbox.txt").write_text(adb("shell", "dumpsys dropbox", limit=60))
        (d / "crashed.txt").write_text(adb("shell", "dumpsys dropbox --print SYSTEM_TOMBSTONE", limit=60))
        # A user build has no su: its crashes are in the logcat and in the drop box alone.
        (d / "tombstones.txt").write_text(adb("shell", "su 0 sh -c 'ls -l /data/tombstones; cat /data/tombstones/tombstone_0?'", limit=120))
        host = subprocess.run(f"cat /proc/loadavg; free -m; df -h /; top -H -b -n1 -p {p.pid} | head -60", shell=True, capture_output=True)
        (d / "host.txt").write_bytes(host.stdout)
        if m := re.search(r"VmHWM:\s+(\d+)", Path(f"/proc/{p.pid}/status").read_text() if p.poll() is None else ""):
            row["mib"] = int(m[1]) // 1024
    os.killpg(reader.pid, signal.SIGKILL)
    reader.wait()
    if p.poll() is None:
        p.send_signal(signal.SIGINT)
        try:
            p.wait(60)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
            row["note"] += " didn't stop on SIGINT"
    elif alive:
        row["note"] += f" emu ended on its own with {p.returncode}"
    said, cat = text(log), text(adb_cat)
    if cat.count("\n") < 1000:
        row["note"] += f" adb logcat has {cat.count(chr(10))} lines"
        cat += text(logcat)
    count = lambda pattern, where: len(re.findall(pattern, where))
    row["kernels"] = count(r"Linux version \d", said)
    row["sf_starts"] = count(r"SurfaceFlinger is starting", cat)
    row["zygote_starts"] = count(r"START com\.android\.internal\.os\.ZygoteInit", cat)
    m = re.search(r"system_server.start_count\]: \[(\d+)", text(d / "state.txt"))
    row["system_servers"] = m[1] if m else "-"
    ages = {l.split()[4]: l.split()[2] for l in text(d / "state.txt").splitlines() if re.search(r"^ *\d+ .* (init|surfaceflinger|zygote64|system_server)$", l)}
    row["ages"] = " ".join(f"{k}={v}" for k, v in ages.items())
    crashed = Counter(n for _, n in set(re.findall(r"pid: (\d+), tid: \d+, name: .*>>> (\S+) <<<", cat)))
    row["crashes"] = ", ".join(f"{k} x{n}" for k, n in crashed.items()) or "none"
    row["tombstones"] = len(re.findall(r" tombstone_\d+$", text(d / "tombstones.txt"), re.M))
    row["dropped"] = len(re.findall(r"_TOMBSTONE\b", text(d / "dropbox.txt")))
    row["aborts"] = str(dict(Counter(re.findall(r"Service '([^']+)' \(pid \d+\) received (?:SIG(?:ABRT|SEGV|BUS|ILL|TRAP|FPE)|signal (?:4|5|6|7|8|11)\\b)", said))))
    anrs = Counter(n for _, n in set(re.findall(r"(\d\d:\d\d:\d\d\.\d+) .*ActivityManager: ANR in (\S+)", cat)))
    row["anrs"] = ", ".join(f"{k} x{n}" for k, n in anrs.items()) or "none"
    fatal = Counter(re.findall(r"FATAL EXCEPTION: (.+)", cat))
    row["fatal"] = ", ".join(f"{k.strip()} x{n}" for k, n in fatal.items()) or "none"
    row["faults"] = count(r"Kernel panic|BUG:|Oops|soft lockup|rcu.*stall", said)
    if "guest fault" in said:
        row["note"] += " " + re.search(r"emu: guest fault.*", said)[0][:200]
    if cpu == "soft" and row["boot_s"] != "-" and SOFT_LINE not in said:
        row["note"] += " NOT ON THE SOFT CPU"
    for l in said.splitlines():
        if re.search(r"passed over|lavapipe needs|SwiftShader", l):
            print("   ", l[:300])
    # A test image has no launcher and draws nothing by design.
    good = row["boot_s"] != "-" and (row["drawn"] == "yes" or "_atd" in str(d)) and not row["faults"]
    refused = "draws with the host's GL" in row["note"]
    row["result"] = "refused" if refused else "ok" if good else "FAIL"
    return row


def run():
    job, emu, out = json.loads(os.environ["RUN"]), str(Path("emu").resolve()), Path("out")
    cpu, bad = job["cpu"], False
    env = {"soft": {"EMU_X86_CPU": "soft"}, "kvm": {"EMU_X86_BOARD": "native"}}[cpu]
    os.environ.update(env)
    host = re.search(r"model name\s*: (.*)", Path("/proc/cpuinfo").read_text())[1]
    out.mkdir()
    (out / "host.txt").write_text(host + "\n")
    print(env, host, flush=True)
    rows = open(out / "rows.jsonl", "a")
    specs = [(i.split("*")[0], "*" in i) for i in job["images"] for _ in range(int((i + "*1").split("*")[1]))]
    for at, (spec, once) in enumerate(specs):
        api, tag, *shape = spec.split(":")
        shape = shape[0] if shape else "4x4096"
        cores, mb = shape.split("x")
        for attempt in (1,) if once else (1, 2):
            avd, results = f"a{attempt}-{int(time.time())}", []
            print(f"::group::{spec} on {cpu}, try {attempt}", flush=True)
            for channel in ("stable", "beta", "dev", "canary"):
                cmd = [emu, "-provision", api, "-tag", tag, "-abi", "x86_64", "-channel", channel, "-create-avd", avd]
                cmd += ["-no-golden", "-cores", cores, "-memory", mb]
                got = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout.decode("utf-8", "replace")
                if (Path(os.environ["ANDROID_AVD_HOME"]) / f"{avd}.ini").exists() or "no stable archive" not in got and channel == "stable":
                    break
            print(got[-1500:])
            subprocess.run([f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "start-server"], capture_output=True)
            if not (Path(os.environ["ANDROID_AVD_HOME"]) / f"{avd}.ini").exists():
                results.append({"boot": 0, "result": "NOT PROVISIONED", "note": got.strip().splitlines()[-1][:300]})
            else:
                for n in (1,) if once else (1, 2):
                    results.append({"boot": n, **boot(emu, cpu, avd, once, out / f"{at}-{api}-{tag}-{shape}" / f"try{attempt}-boot{n}")})
                    if results[-1]["result"] == "refused":
                        break
            print("::endgroup::")
            for r in results:
                r = {"image": f"{api}:{tag}", "shape": shape, "cpu": cpu, "try": attempt, "host": host, **r}
                rows.write(json.dumps(r) + "\n")
                rows.flush()
                print("ROW " + "\t".join(str(r.get(f, "-")) for f in FIELDS), flush=True)
            subprocess.run(f"rm -rf {os.environ['ANDROID_AVD_HOME']}/{avd}.*", shell=True)
            if not any(r["result"] in ("FAIL", "NOT PROVISIONED") for r in results):
                break
            bad = True
        if specs[at + 1 : at + 2] != [(spec, once)]:
            subprocess.run(["rm", "-rf", f"{os.environ['ANDROID_HOME']}/system-images"])
    qemus = subprocess.run("find $ANDROID_HOME -iname '*qemu*' -not -path '*/system-images/*' | head; pgrep -a qemu; command -v qemu-system-x86_64", shell=True, capture_output=True, text=True).stdout
    print("qemu on this host:", qemus or "none")
    sys.exit(bad)


{"plan": plan, "run": run}[sys.argv[1]]()
