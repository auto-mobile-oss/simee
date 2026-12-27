#!/usr/bin/env python3
"""The jobs of .github/workflows/x86-soft-images.yml.

  An image can end in `*N`: N first boots, each from an AVD of its own, and nothing after them.
  plan   .github/x86-soft-images.txt as job outputs: a job a line, `<arm>[+<arm>...] <api>:<tag>[:<cores>x<MB>]...`
         Arms: `soft`, what emu picks without KVM; `kvm`; `kvm@12`, KVM with 12% of a CPU for each vCPU and soft's timeouts;
         `kvm~75`, KVM with SystemUI, and nothing else, stopped for 75% of its first minute (needs an image with `su`)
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
CGROUPS = Path("/sys/fs/cgroup")
FIELDS = "image shape cpu try boot result boot_s emu_s drawn settings late renderer kernels system_servers ages crashes tombstones dropped aborts anrs faults fatal mib slowed note".split()


def plan():
    lines = [l.split() for l in (HERE / "x86-soft-images.txt").read_text().splitlines() if l.strip() and l[0] != "#"]
    jobs = [{"cpu": l[0], "images": [w for w in l[1:] if "=" not in w], "build": "".join(w[6:] for w in l if w.startswith("build=")), "name": re.sub(r"[^\w.-]", "-", l[0]) + "-" + re.sub(r"[^\w.-]", "-", l[1])} for l in lines]
    for n, j in enumerate(jobs):
        j["name"] += f"-{n}"
    assert len({j["name"] for j in jobs}) == len(jobs) and all(re.fullmatch(r"soft|kvm([@~]\d+)?", a) for j in jobs for a in j["cpu"].split("+"))
    with open(os.environ["GITHUB_OUTPUT"], "a") as out:
        # `.github/x86-soft-images.build` names an earlier run whose emu these jobs take.
        build = HERE / "x86-soft-images.build"
        out.write(f"jobs={json.dumps(jobs)}\nbuild={text(build).strip()}\n")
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


def root(path, words):
    subprocess.run(["sudo", "tee", str(path)], input=words.encode(), stdout=subprocess.DEVNULL, check=True)


def slow_down(pid, percent):
    """Gives each vCPU's thread, and no other, `percent` of a CPU, in periods as short as the kernel allows."""
    period, slowed = max(10_000, -(-100_000 // percent)), 0
    for task in Path(f"/proc/{pid}/task").iterdir():
        try:
            name = (task / "comm").read_text().strip()
        except OSError:  # A thread that ended while they were listed.
            continue
        if not re.fullmatch(r"vcpu\d+", name):
            continue
        group = CGROUPS / f"slow-{name}"
        if not group.exists():
            subprocess.run(["sudo", "mkdir", str(group)], check=True)
            root(group / "cgroup.type", "threaded")
        root(group / "cpu.max", f"{-(-period * percent // 100)} {period}")
        if not slowed:
            root(CGROUPS / "cgroup.procs", str(pid))
        root(group / "cgroup.threads", task.name)
        slowed += 1
    return slowed


def hold(percent, d):
    """Stops SystemUI's process for `percent` of each 200 ms, for 60 s from when it is first there."""
    off, on = percent * 2 / 1000, (100 - percent) * 2 / 1000
    loop = (
        'p=; while [ -z "$p" ]; do p=$(pidof com.android.systemui); done; echo pid $p at $(date +%T); e=$(($(date +%s)+60)); n=0; '
        f"while [ $(date +%s) -lt $e ] && kill -STOP $p; do sleep {off:.3f}; kill -CONT $p; sleep {on:.3f}; n=$((n+1)); done; "
        "kill -CONT $p; echo $n stops until $(date +%T)"
    )
    adb_bin = f'"$ANDROID_HOME/platform-tools/adb" -s emulator-{PORT} shell'
    script = f'until {adb_bin} true; do sleep 0.1; done 2>/dev/null; exec {adb_bin} "$HOLD"'
    with open(d / "held.txt", "wb") as f:
        return subprocess.Popen(["bash", "-c", script], stdout=f, stderr=f, env={**os.environ, "HOLD": f"su 0 sh -c '{loop}'"}, start_new_session=True)


def wake():
    """A watch turns its screen off after 10 s, and a picture of that is black."""
    adb("shell", "input keyevent KEYCODE_WAKEUP")
    time.sleep(5)


def boot(emu, arm, avd, once, d):
    arm, _, held = arm.partition("~")
    cpu, _, percent = arm.partition("@")
    limit = LIMIT["soft" if percent else cpu]
    d.mkdir(parents=True)
    log, logcat = d / "log", d / "logcat"
    cmd = [emu, "-avd", avd, "-port", PORT, "-profile", "full", "-no-audio", "-verbose", "-show-kernel", "-logcat-output", str(logcat)]
    if cpu == "kvm":
        cmd += ["-accel", "on"]
    row = {"slowed": "-", "result": "?", "boot_s": "-", "emu_s": "-", "drawn": "no", "settings": "-", "late": "-", "note": ""}
    start = time.monotonic()
    with open(log, "wb") as f:
        p = subprocess.Popen(cmd, stdout=f, stderr=f)
    # `-logcat-output` stays empty on a user build (TV, Wear, Play Store): adb's own logcat has those too.
    adb_cat = d / "adb-logcat"
    follow = f'while :; do timeout 1800 "$ANDROID_HOME/platform-tools/adb" -s emulator-{PORT} logcat -b all -v threadtime; sleep 2; done'
    with open(adb_cat, "wb") as f:
        reader = subprocess.Popen(["bash", "-c", follow], stdout=f, stderr=subprocess.DEVNULL, start_new_session=True)
    holder = hold(int(held), d) if held else None
    slowed = 0
    while True:
        if percent and slowed < 4:
            # Before Android's own code: the kernel's first second or two runs at full speed.
            slowed = slow_down(p.pid, int(percent))
            row["slowed"] = f"{slowed} vCPUs"
        took = time.monotonic() - start
        if m := re.search(r"emu: boot completed in ([\d.]+)s", text(log)):
            row["boot_s"], row["emu_s"] = f"{took:.1f}", m[1]
            break
        if p.poll() is not None:
            row["note"] = f"emu exited with {p.returncode}: " + (text(log).strip().splitlines() or [""])[-1][:300]
            break
        if took > limit:
            row["note"] = f"no boot in {limit} s"
            break
        time.sleep(0.2 if percent and slowed < 4 else 1)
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
        wake()
        row["settings"] = "yes" if shot(d / "settings.png") else "no"
        if once:
            time.sleep(15)
    if row["boot_s"] != "-" and not once:
        # Later, back at the launcher: what a slow image shows once it has settled.
        adb("shell", "input keyevent KEYCODE_HOME")
        time.sleep(LATE)
        wake()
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
    if holder:
        if holder.poll() is None:
            os.killpg(holder.pid, signal.SIGKILL)
        holder.wait()
        row["note"] += " held: " + " ".join(text(d / "held.txt").split())[-120:]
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
    row["aborts"] = str(dict(Counter(re.findall(r"Service '([^']+)' \(pid \d+\) received (?:SIG(?:ABRT|SEGV|BUS|ILL|TRAP|FPE)|signal (?:4|5|6|7|8|11)\b)", said))))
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
    arms, bad = job["cpu"].split("+"), False
    host = re.search(r"model name\s*: (.*)", Path("/proc/cpuinfo").read_text())[1]
    out.mkdir()
    (out / "host.txt").write_text(host + "\n")
    release = subprocess.run("cat $ANDROID_HOME/simee/renderer-fork/*/fork.properties; ./emu -version | head -5", shell=True, capture_output=True, text=True).stdout
    (out / "build.txt").write_text(f"emu of run {job.get('build') or 'x86-soft-images.build'}\n{release}")
    print(release, flush=True)
    print(arms, host, flush=True)
    rows = open(out / "rows.jsonl", "a")
    specs = [(i.split("*")[0], "*" in i) for i in job["images"] for _ in range(int((i + "*1").split("*")[1]))]
    for at, (spec, once, arm) in enumerate([(*s, a) for s in specs for a in arms]):
        # Without KVM emu picks simee's own CPU by itself, which its log has to say.
        for name in ("EMU_X86_BOARD", "EMU_X86_CPU", "EMU_TIMEOUT_MULTIPLIER"):
            os.environ.pop(name, None)
        if arm != "soft":
            os.environ["EMU_X86_BOARD"] = "native"
        if "@" in arm or ("~" in job["cpu"] and arm != "soft"):
            os.environ["EMU_TIMEOUT_MULTIPLIER"] = "10"
        subprocess.run(["sudo", "chmod", "0600" if arm == "soft" else "0666", "/dev/kvm"], check=True)
        if os.access("/dev/kvm", os.R_OK) == (arm == "soft"):
            sys.exit(f"/dev/kvm on {arm}: the wrong access")
        api, tag, *shape = spec.split(":")
        shape = shape[0] if shape else "4x4096"
        cores, mb = shape.split("x")
        for attempt in (1,) if once or len(arms) > 1 else (1, 2):
            avd, results = f"a{attempt}-{int(time.time())}", []
            print(f"::group::{spec} on {arm}, try {attempt}", flush=True)
            for channel in ("stable", "beta", "dev", "canary"):
                cmd = [emu, "-provision", api, "-tag", tag, "-abi", "x86_64", "-channel", channel, "-create-avd", avd]
                cmd += ["-no-golden", "-cores", cores, "-memory", mb]
                got = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT).stdout.decode("utf-8", "replace")
                if (Path(os.environ["ANDROID_AVD_HOME"]) / f"{avd}.ini").exists():
                    break
            print(got[-1500:])
            subprocess.run([f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "start-server"], capture_output=True)
            if not (Path(os.environ["ANDROID_AVD_HOME"]) / f"{avd}.ini").exists():
                results.append({"boot": 0, "result": "NOT PROVISIONED", "note": got.strip().splitlines()[-1][:300]})
            else:
                for n in (1,) if once else (1, 2):
                    results.append({"boot": n, **boot(emu, arm, avd, once, out / f"{at}-{arm}-{api}-{tag}-{shape}" / f"try{attempt}-boot{n}")})
                    if results[-1]["result"] == "refused":
                        break
            print("::endgroup::")
            for r in results:
                r = {"image": f"{api}:{tag}", "shape": shape, "cpu": arm, "at": at, "try": attempt, "host": host, **r}
                rows.write(json.dumps(r) + "\n")
                rows.flush()
                print("ROW " + "\t".join(str(r.get(f, "-")) for f in FIELDS), flush=True)
            subprocess.run(f"rm -rf {os.environ['ANDROID_AVD_HOME']}/{avd}.*", shell=True)
            if not any(r["result"] in ("FAIL", "NOT PROVISIONED") for r in results):
                break
            bad = True
        if all(s != (spec, once) for s in specs[at // len(arms) + 1 :]) and arm == arms[-1]:
            subprocess.run(["rm", "-rf", f"{os.environ['ANDROID_HOME']}/system-images"])
    qemus = subprocess.run("find $ANDROID_HOME -iname '*qemu*' -not -path '*/system-images/*' | head; pgrep -a qemu; command -v qemu-system-x86_64", shell=True, capture_output=True, text=True).stdout
    print("qemu on this host:", qemus or "none")
    sys.exit(bad)


{"plan": plan, "run": run}[sys.argv[1]]()
