#!/usr/bin/env python3
"""Frame rate of the same two apps on simee (QEMU, simee's own CPU, KVM as a reference) and on apksim, in turns on one runner.

simee's boots and helpers are x86_use.py's (work/x86-use-bench). Every arm gets the same 720x1280 screen, the same swipes at
the same times, and one counting rule: frames drawn in the window, over the window's wall time. Not for docs/benchmarks.md.
"""

import json
import os
import re
import socket
import statistics
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import x86_use as base  # noqa: E402
from x86_use import APKS, AVDS, BIN, OUT, Api, adb, cpu_seconds, say, shell  # noqa: E402

base.ARMS["soft"] = ({"EMU_X86_CPU": "soft"}, [], False, r"guest CPU i[ns] simee's own x86-64 CPU")
IMAGE = os.environ["APKSIM_IMAGE"]
PORT = 7400
TESTAPP, PLAYGROUND = "dev.apksim.composeapp", "dev.jasonpearson.automobile.playground"
APPS = {
    TESTAPP: ("apksim's test app", "apksim-testapp.apk", f"{TESTAPP}/.MainActivity"),
    PLAYGROUND: ("simee's playground", "playground-app-debug.apk", f"{PLAYGROUND}/.MainActivity"),
}
STAGES = {"apksim": 60, "apksim-120": 120}


def memory(pid):
    """MB, proportional set size of all processes (root, as a container's are)."""
    total = 0
    for at in base.children(pid):
        said = subprocess.run(["sudo", "cat", f"/proc/{at}/smaps_rollup"], capture_output=True, text=True).stdout
        total += int((re.search(r"(?m)^Pss: +(\d+)", said) or [0, 0])[1])
    return total / 1024


class Simee:
    """The app on a booted device."""

    def __init__(self, use):
        self.use, self.api, self.pid, self.package = use, Api(str(BIN / "simee")), use.emu.pid, None

    def start(self, package):
        self.package = package
        shell(f"am force-stop {package}; am start -W -n {APPS[package][2]}")

    def tap_text(self, text, wait=0):
        try:
            self.api("tap", selector={"text": text, "exactText": True}, search_ms=int(wait * 1000))
            return True
        except RuntimeError as e:
            say(f"tap {text!r}: {str(e)[:160]}")
            return False

    def swipe(self, y1, y2, ms):
        self.api("swipe", x1=360, y1=y1, x2=360, y2=y2, duration_ms=ms)

    def shot(self, path):
        subprocess.run([str(BIN / "simee"), "screenshot", "bench", path], check=True, capture_output=True, timeout=60)

    def mine(self, more=""):
        said = shell(f"dumpsys gfxinfo {self.package} {more}")
        parts = re.split(r"(?m)^\*\* Graphics info for pid \d+ \[([^\]]+)\] \*\*", said)
        return next((b for n, b in zip(parts[1::2], parts[2::2]) if n == self.package), said)

    def reset(self):
        shell(f"dumpsys gfxinfo {self.package} reset")

    def frames(self):
        said = self.mine("framestats")
        found = {"frames": int(re.search(r"Total frames rendered: (\d+)", said)[1])}
        for p in ("50", "90"):
            if m := re.search(rf"{p}th percentile: (\d+)ms", said):
                found[f"frame time p{p}, ms"] = int(m[1])
        # The last 120 frames of each window: the time from one frame's end to the next one's.
        gaps = []
        for block in re.findall(r"---PROFILEDATA---\n(.*?)---PROFILEDATA---", said, re.S):
            rows = [r.split(",") for r in block.strip().splitlines()]
            if len(rows) > 2 and "FrameCompleted" in rows[0]:
                at, flags = rows[0].index("FrameCompleted"), rows[0].index("Flags")
                ends = sorted(int(r[at]) for r in rows[1:] if r[flags] == "0" and int(r[at]) > 0)
                gaps += [(b - a) / 1e6 for a, b in zip(ends, ends[1:]) if b - a < 250e6]
        if len(gaps) > 20:
            gaps.sort()
            found["gap between frames p50, ms"] = gaps[len(gaps) // 2]
            found["gap between frames p95, ms"] = gaps[int(len(gaps) * 0.95)]
        return found

    def close(self):
        self.api.close()


class Apksim:
    """The app in apksim's container: the app is the device, so another app is another container."""

    def __init__(self, use, hertz):
        self.use, self.hertz, self.name, self.pid = use, hertz, "apksim-bench", None

    def start(self, package):
        self.close()
        apk = APPS[package][1]
        cmd = ["docker", "run", "-d", "--name", self.name, "--security-opt", "no-new-privileges", "-p", f"127.0.0.1:{PORT}:{PORT}"]
        cmd += ["-v", f"{APKS}:/work:ro", "-v", "apksim-cache:/opt/apksim/work/cache", IMAGE, "--device", "360x640@2"]
        cmd += ["--control", str(PORT), "--control-bind", "0.0.0.0", f"/work/{apk}"]
        began = time.monotonic()
        subprocess.run(cmd, check=True, capture_output=True, text=True)
        while time.monotonic() - began < 120:
            if "first-frame" in self.log():
                break
            time.sleep(0.05)
        else:
            raise RuntimeError(f"no first frame: {self.log()[-600:]}")
        self.took = time.monotonic() - began
        self.pid = int(subprocess.run(["docker", "inspect", "-f", "{{.State.Pid}}", self.name], check=True, capture_output=True, text=True).stdout)
        say(f"apksim: maxfps: {self.ask(f'maxfps {self.hertz}')}")

    def log(self):
        got = subprocess.run(["docker", "logs", self.name], capture_output=True, text=True, errors="replace")
        return got.stdout + got.stderr

    def ask(self, command):
        with socket.create_connection(("127.0.0.1", PORT), 60) as s:
            s.sendall((command + "\n").encode())
            return s.makefile(errors="replace").readline().strip()

    def tap_text(self, text, wait=0):
        end = time.monotonic() + wait
        while True:
            said = self.ask(f"tap-text {text}")
            if said.startswith("tapped"):
                return True
            if time.monotonic() >= end:
                say(f"tap {text!r}: {said[:160]}")
                return False
            time.sleep(0.5)

    def swipe(self, y1, y2, ms):
        self.ask(f"swipe 360 {y1} 360 {y2} {ms}")

    def shot(self, path):
        said = self.ask("shot /tmp/s.png")
        time.sleep(0.5)
        subprocess.run(["docker", "cp", f"{self.name}:/tmp/s.png", path], check=True, capture_output=True)
        if said != "ok":
            say(f"shot: {said[:200]}")

    def reset(self):
        self.ask("fps"), self.ask("frames")

    def frames(self):
        fps, gaps = self.ask("fps"), self.ask("frames")
        say(f"apksim: {fps} || {gaps[:300]}")
        found = {"frames": int(re.search(r"frames=(\d+)", fps)[1])}
        costs = [re.search(rf"\b{k}=([\d.]+)", fps) for k in ("looper", "record", "raster")]
        if all(costs):
            found["main and raster threads' mean per frame, ms"] = sum(float(c[1]) for c in costs)
        for p in ("50", "95"):
            if m := re.search(rf"\bp{p}=([\d.]+)ms", gaps):
                found[f"gap between frames p{p}, ms"] = float(m[1])
        return found

    def close(self):
        if self.pid:
            (OUT / f"{self.use.name}-{int(time.time())}.apksim.log").write_text(self.log())
        subprocess.run(["docker", "rm", "-f", self.name], capture_output=True)
        self.pid = None


class Fps(base.Use):
    def prepare(self):
        """The disk of all measured boots, with both apps used once, and apksim's cache the same way."""
        self.name = "prepare"
        self.disk("virgin")
        if self.boot("prepare", "kvm") is None:
            sys.exit("KVM's boot, which makes the disk, failed")
        time.sleep(45)
        for _, apk, _ in APPS.values():
            adb("install", "-r", "-g", str(APKS / apk))
        shell("svc power stayon true; settings put system screen_off_timeout 1800000; settings put secure immersive_mode_confirmations confirmed")
        device = Simee(self)
        try:
            self.once(device, "kvm")
        finally:
            device.close()
        shell("input keyevent KEYCODE_HOME; sync")
        time.sleep(15)
        shell("sync; reboot -p", check=False)
        try:
            self.emu.wait(60)
        except subprocess.TimeoutExpired:
            pass
        self.stop("kvm")
        device = Apksim(self, 60)
        try:
            self.once(device, "apksim")
        finally:
            device.close()
        self.samples.clear(), self.notes.clear(), self.broken.clear()
        (OUT / "samples.tsv").unlink(missing_ok=True)
        (AVDS / "bench.avd").rename(AVDS / "bench.kept")

    def once(self, device, arm):
        for package in APPS:
            device.start(package)
            self.trying(arm, f"first use of {package}", lambda: self.ready(device, package))
            time.sleep(5)
            self.trying(arm, "screenshot", lambda: device.shot(str(OUT / f"prepare-{arm}-{package.split('.')[1]}.png")))

    def ready(self, device, package):
        """Past the playground's first screens, if they show."""
        time.sleep(6)
        if package == PLAYGROUND:
            device.tap_text("Skip")
            time.sleep(3)
            device.tap_text("Continue as Guest")
            time.sleep(4)

    def window(self, arm, what, device, seconds, act):
        """Frames drawn while `act` goes on, over the time it took, `seconds` by its schedule."""

        def run():
            device.reset()
            before, began = cpu_seconds(device.pid), time.monotonic()
            act(began)
            time.sleep(max(0, began + seconds - time.monotonic()))
            took, used = time.monotonic() - began, cpu_seconds(device.pid) - before
            found = device.frames()
            self.add(arm, f"{what}: frames a second", found.pop("frames") / took)
            for key, value in found.items():
                self.add(arm, f"{what}: {key}", value)
            self.add(arm, f"{what}: host CPU, cores", used / took)
            if took > seconds + 0.5:
                self.add(arm, f"{what}: the schedule ran over by, s", took - seconds)

        self.trying(arm, what, run)

    def scenes(self, arm, device, package):
        name = APPS[package][0]

        def swipes(began):
            for i in range(20):
                device.swipe(*((1000, 400) if i % 2 == 0 else (400, 1000)), 300)
                time.sleep(max(0, began + 1.3 * (i + 1) - time.monotonic()))

        def drags(began):
            for i in range(4):
                device.swipe(*((1000, 400) if i % 2 == 0 else (400, 1000)), 4000)
                time.sleep(max(0, began + 4.2 * (i + 1) - time.monotonic()))

        for run in ("first", "second"):
            self.window(arm, f"{name}: swipes, {run} run", device, 26, swipes)
            time.sleep(2)
        self.trying(arm, "screenshot", lambda: device.shot(str(OUT / f"{self.name}-{package.split('.')[1]}.png")))
        self.window(arm, f"{name}: finger always moving", device, 16.8, drags)
        self.add(arm, f"{name}: memory after scrolling (PSS), MB", memory(device.pid))
        if package == TESTAPP:
            if device.tap_text("Shader", 15):
                time.sleep(4)
                self.window(arm, f"{name}: animated shader screen", device, 12, lambda began: None)
                self.trying(arm, "screenshot", lambda: device.shot(str(OUT / f"{self.name}-shader.png")))
            else:
                self.broken.append((self.round, arm, "shader", "its tab wasn't found"))

    def part_fps(self, arm, name):
        self.name = name
        if arm in STAGES:
            device = Apksim(self, STAGES[arm])
            try:
                for package in APPS:
                    device.start(package)
                    self.add(arm, f"from nothing to {APPS[package][0]}'s first frame, s", device.took)
                    self.ready(device, package)
                    time.sleep(4)
                    self.scenes(arm, device, package)
            finally:
                device.close()
            return
        self.disk("kept")
        if self.boot(name, arm) is None:
            self.stop(arm)
            return
        device = Simee(self)
        try:
            device.start(TESTAPP)
            self.add(arm, f"from nothing to {APPS[TESTAPP][0]}'s first frame, s", time.monotonic() - self.began)
            self.quiet(arm)
            for package in APPS:
                device.start(package)
                self.ready(device, package)
                time.sleep(4)
                self.scenes(arm, device, package)
            self.lived(arm, name)
        finally:
            device.close()
            self.stop(arm)

    def run(self):
        self.prepare()
        shift = int(os.environ.get("REPLICA", "0"))
        for self.round in range(1, self.rounds + 1):
            n = (self.round - 1 + shift) % len(self.arms)
            for arm in self.arms[n:] + self.arms[:n]:
                try:
                    getattr(self, f"part_{self.part}")(arm, f"{self.part}-{arm}-{self.round}")
                except (RuntimeError, OSError, subprocess.SubprocessError) as e:
                    self.broken.append((self.round, arm, "the whole turn", f"{type(e).__name__}: {str(e)[:300]}"))
                    say(f"BROKEN {self.round} {arm}: {e}")
            self.table()


if __name__ == "__main__":
    Fps("fps").run()
