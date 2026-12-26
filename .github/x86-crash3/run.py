#!/usr/bin/env python3
"""Throwaway (#5377).  run.py host | guest <kvm|soft> <api> <tag> <seconds of ART stress> <seconds a uffd arm>"""
import lzma, os, re, signal, subprocess, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = Path("out"); OUT.mkdir(exist_ok=True)
SERIAL = "emulator-5554"
METHODS = 40
CLASSES = 400


def sh(cmd, **kw):
    print("+", cmd, flush=True)
    return subprocess.run(cmd, shell=True, check=kw.pop("check", True), **kw)


def say(line):
    print(line, flush=True)
    with open(OUT / "results.txt", "a") as f:
        f.write(line + "\n")


def uffd(run, seconds):
    for page, fix in ((16384, 0), (4096, 0), (16384, 1)):
        for readers in (4, 16):
            for pages in (4, 64):
                got = run(f"{page} {seconds} {readers} {pages} {fix}")
                say(f"UFFD {got.strip()[-600:]}")


def build_uffd():
    sh(f"gcc -O2 -static -pthread -Wall -o uffd-race {HERE}/uffd-race.c")


def host():
    build_uffd()
    say(sh("uname -r; grep -m1 'model name' /proc/cpuinfo; nproc", capture_output=True, text=True).stdout)
    def run(args):
        p = subprocess.run(f"sudo ./uffd-race {args}", shell=True, capture_output=True, text=True)
        return p.stdout + p.stderr + (f" exit {p.returncode} ({args})" if p.returncode else "")
    uffd(run, 20)


def adb(cmd, limit=120):
    try:
        p = subprocess.run([f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", SERIAL, *cmd], capture_output=True, timeout=limit)
        return (p.stdout + p.stderr).decode("utf-8", "replace")
    except subprocess.TimeoutExpired as e:
        return (e.stdout or b"").decode("utf-8", "replace") + "\n(timed out)"


def dexes():
    tools = sorted(Path("/usr/local/lib/android/sdk/build-tools").iterdir())[-1]
    jar = sorted(Path("/usr/local/lib/android/sdk/platforms").glob("android-3[4-6]/android.jar"))[-1]
    src = Path("gen/g"); src.mkdir(parents=True)
    for c in range(CLASSES):
        body = "\n".join(f"  public int m{m}(int x) {{ return x + {m}; }}" for m in range(METHODS))
        total = " + ".join(f"m{m}(x)" for m in range(METHODS))
        (src / f"C{c}.java").write_text(
            f"package g;\npublic class C{c} implements java.util.function.IntUnaryOperator {{\n{body}\n  public int applyAsInt(int x) {{ return {total}; }}\n}}\n")
    sh(f"javac --release 11 -cp {jar} -d cls-g gen/g/*.java && javac --release 11 -cp {jar} -d cls-s {HERE}/java/Stress.java")
    for name in "gs":
        sh(f"mkdir -p dex-{name} && {tools}/d8 --min-api 34 --lib {jar} --output dex-{name} $(find cls-{name} -name '*.class')")


def disassemble():
    """What stands at the crash, and what the image's own libart does. Only text of a few functions is kept."""
    adb(["pull", "/system/framework/oat/x86_64/services.odex", "services.odex"])
    adb(["pull", "/apex/com.android.art/lib64/libart.so", "libart.so"])
    sh(f"readelf -n services.odex libart.so | grep -i 'build id' | tee {OUT}/build-ids.txt", check=False)
    sh(f"objdump -d --start-address=0x4a1880 --stop-address=0x4a1a40 services.odex > {OUT}/getInstantAppPackageName.txt", check=False)
    sh("objcopy --dump-section .gnu_debugdata=dbg.xz libart.so /dev/null", check=False)
    if Path("dbg.xz").exists():
        Path("dbg.elf").write_bytes(lzma.decompress(Path("dbg.xz").read_bytes()))
        sh(f"nm -C -S dbg.elf | grep -i 'MarkCompact\\|ZeroMemory\\|ZeroAndRelease\\|SigbusHandler' > {OUT}/libart-symbols.txt", check=False)
        for line in (OUT / "libart-symbols.txt").read_text().splitlines():
            m = re.match(r"(\w+) (\w+) \w (.*(?:MapUpdatedLinearAllocPages|CopyIoctl|ConcurrentlyProcessLinearAllocPage|ZeropageIoctl).*)", line)
            if m:
                a, n = int(m[1], 16), int(m[2], 16)
                name = re.sub(r"\W+", "-", m[3])[:80]
                sh(f"objdump -d --start-address={a:#x} --stop-address={a+n:#x} libart.so > '{OUT}/libart-{name}.txt'", check=False)


def guest(cpu, api, tag, stress_s, arm_s):
    build_uffd()
    dexes()
    emu = str(Path("emu").resolve())
    env = {"soft": {"EMU_X86_CPU": "soft"}, "kvm": {"EMU_X86_BOARD": "native"}}[cpu]
    os.environ.update(env)
    say(f"{cpu} {api}:{tag} on " + re.search(r"model name\s*: (.*)", Path("/proc/cpuinfo").read_text())[1])
    sh(f"{emu} -provision {api} -tag {tag} -abi x86_64 -channel stable -create-avd a -no-golden -cores 4 -memory 4096 | tail -5")
    cmd = [emu, "-avd", "a", "-port", "5554", "-no-audio", "-verbose", "-show-kernel", "-logcat-output", str(OUT / "logcat")]
    if cpu == "kvm":
        cmd += ["-accel", "on"]
    log = open(OUT / "log", "wb")
    p = subprocess.Popen(cmd, stdout=log, stderr=log)
    try:
        for _ in range(1200):
            if b"emu: boot completed in" in (OUT / "log").read_bytes() or p.poll() is not None:
                break
            time.sleep(1)
        time.sleep(60)
        say(adb(["root"]).strip())
        time.sleep(5)
        adb(["wait-for-device"])
        say("guest: " + adb(["shell", "uname -r; getconf PAGE_SIZE; getprop ro.build.fingerprint; id; cat /apex/apex-info-list.xml | grep -o 'com.android.art\\\"[^>]*versionCode=\\\"[0-9]*' "]).strip())
        if api == "35" and "ps16k" in tag:
            disassemble()
        adb(["push", "uffd-race", "/data/local/tmp/uffd-race"])
        adb(["push", "dex-g/classes.dex", "/data/local/tmp/g.dex"])
        adb(["push", "dex-s/classes.dex", "/data/local/tmp/s.dex"])
        adb(["shell", "chmod 755 /data/local/tmp/uffd-race; chmod 444 /data/local/tmp/*.dex"])
        if arm_s:
            uffd(lambda args: adb(["shell", f"/data/local/tmp/uffd-race {args}"], arm_s * 6 + 60), arm_s)
        end = time.monotonic() + stress_s
        n = gcs = crashed = 0
        while time.monotonic() < end and p.poll() is None:
            n += 1
            took = int(min(300, max(30, end - time.monotonic())))
            got = adb(["shell", f"CLASSPATH=/data/local/tmp/s.dex app_process64 /system/bin Stress /data/local/tmp/g.dex {4 if n % 2 else 16} {CLASSES} 6 {took}; echo EXIT $?"], took * 2 + 240)
            (OUT / f"stress-{n}.txt").write_text(got[-20000:])
            m = re.findall(r"GCS (\d+) CALLS (\d+) ERRORS (\d+)", got)
            gcs += int(m[-1][0]) if m else 0
            code = re.search(r"EXIT (\d+)", got)
            bad = not code or code[1] != "0"
            crashed += bad
            say(f"STRESS run {n}, {4 if n % 2 else 16} threads, for {took}s: {m[-1] if m else 'nothing'} exit {code and code[1]} {'CRASH' if bad else ''}")
        say(f"STRESS TOTAL {cpu} {api}:{tag}: runs {n}, collections counted {gcs}, crashed {crashed}")
        adb(["pull", "/data/tombstones", str(OUT / "tombstones")], 300)
    finally:
        if p.poll() is None:
            p.send_signal(signal.SIGINT)
            try:
                p.wait(60)
            except subprocess.TimeoutExpired:
                p.kill()


if sys.argv[1] == "host":
    host()
else:
    guest(sys.argv[2], sys.argv[3], sys.argv[4], int(sys.argv[5]), int(sys.argv[6]))
