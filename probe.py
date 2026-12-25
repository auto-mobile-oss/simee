"""What each image's logs tell of three planted crashes, and what sets ro.hw_timeout_multiplier. On KVM, a throwaway."""
import os, re, signal, subprocess, sys, time, zipfile
from pathlib import Path

OUT = Path("out"); OUT.mkdir(exist_ok=True)
SDK = os.environ["ANDROID_HOME"]
ADB = f"{SDK}/platform-tools/adb"
ENV = {**os.environ, "EMU_X86_BOARD": "native", "EMU_X86_CPU": "kvm", "EMU_QEMU": "/nonexistent"}

def adb(*a, seconds=60):
    try:
        p = subprocess.run([ADB, "-s", "emulator-5554", *a], timeout=seconds, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        return p.stdout.decode(errors="replace").replace("\r", "").strip()
    except subprocess.TimeoutExpired:
        return "TIMED OUT"

def sh(cmd, seconds=60): return adb("shell", cmd, seconds=seconds)
def say(*a): print(*a, flush=True)
def show(title, text, most=30):
    say(f"--- {title}"); [say("   ", l[:230]) for l in text.splitlines()[:most]]

def boot(name, avd, *more, env=None):
    log = OUT / f"{name}.log"
    emu = subprocess.Popen(["bin/emu", "-avd", avd, "-port", "5554", "-no-audio", "-verbose", "-show-kernel", "-logcat-output", str(OUT / f"{name}.logcat"), *more],
                           stdout=log.open("wb"), stderr=subprocess.STDOUT, env={**ENV, **(env or {})})
    end = time.time() + 300
    while time.time() < end and emu.poll() is None and b"emu: boot completed" not in log.read_bytes(): time.sleep(1)
    say(f"== {name}: completed={b'emu: boot completed' in log.read_bytes()} exit={emu.poll()}")
    subprocess.run([ADB, "start-server"]); time.sleep(5)
    return emu

def stop(emu):
    emu.send_signal(signal.SIGINT)
    try: emu.wait(60)
    except subprocess.TimeoutExpired: emu.kill(); emu.wait()

def provision(api, tag):
    avd = f"p-{api}-{tag}"
    p = subprocess.run(["bin/emu", "-provision", api, "-tag", tag, "-abi", "x86_64", "-create-avd", avd, "-no-golden", "-cores", "4", "-memory", "4096"], stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    if p.returncode: say(p.stdout.decode()[-500:])
    return avd

def crashes(api, tag):
    name = f"{api}-{tag}"; emu = boot(name, provision(api, tag))
    show("props", sh("id; getprop ro.build.type; getprop ro.debuggable; getprop ro.adb.secure; getprop ro.hw_timeout_multiplier"))
    show("adb root", adb("root")); time.sleep(4); show("id", sh("id"))
    say("adb logcat -d lines:", len(adb("logcat", "-b", "all", "-d", seconds=120).splitlines())); show("buffers", adb("logcat", "-g"))
    follow = subprocess.Popen([ADB, "-s", "emulator-5554", "logcat", "-b", "all", "-v", "threadtime"], stdout=(OUT / f"{name}.adb-logcat").open("wb"), stderr=subprocess.STDOUT)
    show("install", adb("install", "-r", "-g", "bin/soak.apk", seconds=180))
    for what in ("throw", "signal", "hang"):
        sh("am force-stop dev.simee.soak")
        show(what, sh(f"am start -W -S -n dev.simee.soak/.Main --es do {what} --ei id 1 --ei limit 60"), 4)
        if what == "hang":
            time.sleep(4)
            for _ in range(3): sh("input keyevent KEYCODE_DPAD_DOWN", 15); sh("input tap 200 300", 15); time.sleep(2)
            time.sleep(25)
        time.sleep(6)
    time.sleep(5); follow.kill()
    got = (OUT / f"{name}.adb-logcat").read_text(errors="replace")
    show("logcat over adb says", "\n".join(l for l in got.splitlines() if re.search(r"FATAL EXCEPTION|Fatal signal|ANR in|>>> .* <<<|thrown on purpose|am_crash|am_anr", l)))
    drop = sh("dumpsys dropbox --print | head -c 4000000", 120); (OUT / f"{name}.dropbox").write_text(drop)
    show("dropbox", "\n".join(l for l in drop.splitlines() if re.match(r"\d{4}-\d\d-\d\d \d\d:\d\d:\d\d \S+ \(", l) or l.startswith(("Drop box", "Process: ", "Perm"))), 40)
    info = sh("dumpsys activity exit-info dev.simee.soak"); (OUT / f"{name}.exit-info").write_text(info); show("exit-info", info, 45)
    whole = sh("dumpsys activity exit-info"); (OUT / f"{name}.exit-info-all").write_text(whole)
    say("exit-info, all:", len(whole.splitlines()), "lines;", sorted(set(re.findall(r"reason=\d+ \([^)]*\)+", whole))))
    show("lastanr", sh("dumpsys activity lastanr"), 6)
    show("tombstones", sh("ls -la /data/tombstones /data/anr 2>&1"), 12)
    began = time.time(); show("bugreport", adb("bugreport", str(OUT / f"{name}.zip"), seconds=400)[-300:]); say(f"took {time.time() - began:.0f} s")
    try:
        with zipfile.ZipFile(OUT / f"{name}.zip") as z: show("in it", "\n".join(f"{i.filename} {i.file_size}" for i in z.infolist() if re.search("tombstone|anr|dropbox", i.filename)), 30)
        (OUT / f"{name}.zip").unlink()
    except Exception as e: say("no bugreport:", e)
    stop(emu)

FILES = "/system/build.prop /system_ext/etc/build.prop /vendor/build.prop /vendor/default.prop /vendor/odm/etc/build.prop /odm/etc/build.prop /odm/build.prop /product/etc/build.prop /product/build.prop /vendor_dlkm/etc/build.prop /system_dlkm/etc/build.prop /second_stage_resources/system/etc/ramdisk/build.prop /system/etc/prop.default /default.prop"

def multiplier(api, tag):
    name = f"{api}-{tag}-prop"; avd = provision(api, tag); emu = boot(name, avd, env={"EMU_TIMEOUT_MULTIPLIER": "10"})
    adb("root"); time.sleep(4)
    show("getprop", sh("getprop ro.hw_timeout_multiplier; getprop ro.build.fingerprint; getprop | grep -i timeout"))
    show("files", sh(f"ls -la {FILES} 2>/dev/null; grep -n hw_timeout {FILES} 2>/dev/null"), 40)
    show("rc and the rest", sh("grep -rn hw_timeout /system/etc/init /vendor/etc/init /product/etc/init /system_ext/etc/init /odm/etc/init /vendor/etc /vendor/bin/*.sh /system/etc/*.prop 2>/dev/null"), 20)
    show("imports", sh(f"grep -nE '^ *import ' {FILES} 2>/dev/null"))
    show("around it", sh(f"grep -n -B4 -A4 hw_timeout {FILES} 2>/dev/null"), 40)
    show("bootconfig", sh("cat /proc/bootconfig"), 60)
    show("ro.boot props used by rc", sh("grep -rnohE 'ro\\.boot\\.[A-Za-z0-9_.]+' /vendor/etc/init /vendor/build.prop | sort | uniq -c"), 40)
    show("local.prop", sh("ls -la /data/local.prop /metadata/ota /debug_ramdisk 2>&1"), 10)
    log = (OUT / f"{name}.log").read_text(errors="replace")
    show("init", "\n".join(l for l in log.splitlines() if re.search(r"hw_timeout|ramdisk prop|debuggable|adb_debug|local.prop", l)))
    stop(emu)
    # Android's own debug ramdisk, by emu's own flags: a file init loads after all of the image's.
    sysdir = next(Path(SDK).glob(f"system-images/android-{api}/{tag}/x86_64"))
    tmp = Path("dbg"); subprocess.run("rm -rf dbg; mkdir dbg", shell=True)
    (tmp / "force_debuggable").write_text("")
    (tmp / "adb_debug.prop").write_text("ro.hw_timeout_multiplier=10\n")
    subprocess.run("(cd dbg && printf 'force_debuggable\\nadb_debug.prop\\n' | cpio -o -H newc --owner 0:0) > dbg.cpio && lz4 -l -f dbg.cpio dbg.lz4", shell=True, check=True)
    Path("ramdisk.img").write_bytes((sysdir / "ramdisk.img").read_bytes() + Path("dbg.lz4").read_bytes())
    emu = boot(f"{name}-debug", avd, "-ramdisk", "ramdisk.img", "-writable-system", env={"EMU_TIMEOUT_MULTIPLIER": "1"})
    show("getprop with a debug ramdisk", sh("getprop ro.hw_timeout_multiplier; getprop ro.boot.verifiedbootstate; getprop ro.force.debuggable; getenforce; getprop ro.debuggable"))
    log = (OUT / f"{name}-debug.log").read_text(errors="replace")
    show("init", "\n".join(l for l in log.splitlines() if re.search(r"hw_timeout|ramdisk prop|debuggable|adb_debug|emu: (error|warn)", l)))
    stop(emu)

for what in sys.argv[1:]:
    kind, api, tag = what.split(":")
    try: {"crash": crashes, "prop": multiplier}[kind](api, tag)
    except Exception as e: say(f"!! {what}: {type(e).__name__} {e}")
    subprocess.run("pkill -INT -x emu; sleep 3; rm -rf $ANDROID_AVD_HOME/p-* ", shell=True)
