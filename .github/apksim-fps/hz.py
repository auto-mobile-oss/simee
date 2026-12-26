#!/usr/bin/env python3
"""What lifts Android's own 60 Hz cap on a 120 Hz display (`hw.lcd.vsync=120`): each way tried on one booted device, under KVM."""

import re
import subprocess
import time

import fps
from fps import APKS, APPS, AVDS, OUT, Simee, adb, say, shell

OVERLAY = "com.android.shell:simee_hz"
FABRICATE = "cmd overlay fabricate --target android --name simee_hz android:integer/config_defaultRefreshRate 0x10 {}; cmd overlay enable --user 0 " + OVERLAY
WAYS = {
    "as shipped": ("true", "true"),
    "peak_refresh_rate 120": ("settings put system peak_refresh_rate 120", "settings delete system peak_refresh_rate"),
    "min_refresh_rate 120": ("settings put system min_refresh_rate 120", "settings delete system min_refresh_rate"),
    "preferred display mode": ("cmd display set-user-preferred-display-mode 720 1280 120", "cmd display clear-user-preferred-display-mode"),
    "overlay, default 120": (FABRICATE.format("0x78"), f"cmd overlay disable --user 0 {OVERLAY}"),
    "overlay, default 0": (FABRICATE.format("0x0"), f"cmd overlay disable --user 0 {OVERLAY}"),
    "as shipped again": ("true", "true"),
}
LOOK = {
    "policy": ("SurfaceFlinger", r"primaryRanges=.*?render=(\[[^\]]*\])"),
    "rate": ("SurfaceFlinger", r"renderRate=(\S+)"),
    "display": ("display", r"renderFrameRate ([\d.]+)"),
}


class Hz(fps.Fps):
    def look(self, arm, way):
        for what, (service, pattern) in LOOK.items():
            found = re.search(pattern, shell(f"dumpsys {service}"))
            self.note(arm, f"{way}: {what}", found[1] if found else "nothing")

    def run(self):
        self.round, arm, self.name = 1, "kvm", "hz"
        self.disk("virgin")
        config = AVDS / "bench.avd" / "config.ini"
        config.write_text("\n".join([x for x in config.read_text().splitlines() if not x.startswith("hw.lcd.vsync")] + ["hw.lcd.vsync=120"]) + "\n")
        if self.boot("hz", arm) is None:
            raise SystemExit("no boot")
        time.sleep(30)
        shell("settings put secure immersive_mode_confirmations confirmed; svc power stayon true")
        adb("install", "-r", "-g", str(APKS / APPS["release"][1]))
        say(shell(f"cmd package compile -m speed -f {APPS['release'][2]}"))
        say(shell("ls -la /vendor/etc/displayconfig; for f in /vendor/etc/displayconfig/*; do echo \"== $f\"; cat $f; done; getprop | grep -iE 'refresh|vsync|frame_rate'; ls -laZ /vendor/etc/displayconfig"))
        (OUT / "display.txt").write_text(shell("dumpsys display"))
        device = Simee(self)
        try:
            device.start("release")
            self.ready(device, "release")
            for way, (do, undo) in WAYS.items():
                say(f"{way}: {shell(do, check=False).strip()[:300]}")
                time.sleep(3)
                self.look(arm, way)

                def drags(began):
                    for i in range(2):
                        device.swipe(*((1000, 400) if i % 2 == 0 else (400, 1000)), 4000)
                        time.sleep(max(0, began + 4.2 * (i + 1) - time.monotonic()))

                self.window(arm, way, device, 8.4, drags)
                shell(undo, check=False)
                time.sleep(3)
        finally:
            device.close()
            self.stop(arm)
            self.table()


if __name__ == "__main__":
    Hz("hz").run()
