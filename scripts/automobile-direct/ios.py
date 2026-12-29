"""The iOS rows of scripts/automobile-direct.py: scripts/automobile-harness.sh's list, each call made to
simee and its effect read with the real simctl, `ps` (a simulator's apps are the host's processes),
Apple's text recognition on a simctl screenshot (ocr.swift), and a page in Safari."""

import contextlib
import json
import os
import plistlib
import re
import statistics
import subprocess
import time

from core import (
    Fail,
    NoMethod,
    NotRead,
    Rows,
    drain_pcm,
    recording_dir,
    recording_plays,
    recording_segments,
    require,
    run_tool,
    until,
)

rows = Rows()
SETTINGS, SAFARI = "com.apple.Preferences", "com.apple.mobilesafari"
HERE = os.path.dirname(os.path.abspath(__file__))


class Device:
    """The device, the read-back side: nothing here goes through simee but the gestures that set a row up."""

    platform = "ios"

    def __init__(self, udid, simee, page, tmp):
        self.udid, self.simee, self.page, self.tmp = udid, simee, page, tmp
        self.xcrun = os.environ.get("SIMEE_GATE_REAL_XCRUN") or "/usr/bin/xcrun"
        self.recording = self.recording_id = None
        reader = os.path.join(tmp, "ocr")
        run_tool([self.xcrun, "swiftc", "-O", os.path.join(HERE, "ocr.swift"), "-o", reader], timeout=120)
        self.reader = subprocess.Popen([reader], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        # Awake, unlocked and upright, whatever an interrupted run left. simctl can do none of it.
        self.simee("wake_and_unlock")
        self.simee("rotate", orientation="portrait")
        self.displays = self.screens()
        self.width, self.height = self.picture()[:2]
        # An iPhone Duo's inner screen: Settings is a list beside a page, and "portrait" is the wide way up.
        self.inner = len(self.displays) > 1 and min(self.width, self.height) > 1500
        self.dismiss_gestures()

    def dismiss_gestures(self):
        """The first time VoiceOver starts, iOS explains its gestures in a sheet that outlives it."""
        if self.shows("VoiceOver Gestures"):
            x, y = self.word("OK")
            self.simee("tap", x=round(x), y=round(y))

    def ctl(self, verb, *words, check=True, binary=False, flags=()):
        return run_tool([self.xcrun, "simctl", verb, *flags, self.udid, *words], check=check, binary=binary)

    def picture(self):
        """(width, height, BGRA rows from the top) of a simctl screenshot, of the screen in use on a phone
        with two (an iPhone Duo's other one is exactly black)."""
        path = os.path.join(self.tmp, "screen.bmp")
        shot = None
        for display in self.displays:
            self.ctl("io", "screenshot", "--type=bmp", *display, path)
            shot = bitmap(path)
            if len(self.displays) == 1 or any(max(line[x] for line in shot[2][::97] for x in range(c, len(line), 388)) for c in (0, 1, 2)):
                # The one in use is read first the next time.
                self.displays.sort(key=lambda d: d != display)
                return shot
        return shot

    def screens(self):
        """The `--display` words of each screen simctl can capture; one without them where there is only one."""
        path = os.path.join(self.tmp, "screen.bmp")
        done = subprocess.run([self.xcrun, "simctl", "io", self.udid, "screenshot", "--type=bmp", path], capture_output=True, text=True)
        named = re.findall(r"--display=\d+", done.stderr) if "Cannot choose between" in done.stderr else []
        return [[d] for d in named] or [[]]

    def text(self):
        """The text on the screen: (text, x, y, width, height) each, in the screen's pixels."""
        self.picture()
        self.reader.stdin.write(os.path.join(self.tmp, "screen.bmp") + "\n")
        self.reader.stdin.flush()
        return [tuple(t) for t in json.loads(self.reader.stdout.readline())]

    def shows(self, *words):
        """Whether every one of `words` is a line on the screen."""
        lines = {t[0] for t in self.text()}
        return all(w in lines for w in words)

    def word(self, text):
        """The middle of the line `text` on the screen, or None."""
        return next(((x + w / 2, y + h / 2) for t, x, y, w, h in self.text() if t == text), None)

    def apps(self):
        """The simulator's app processes: {bundle id: pid}."""
        found = {}
        for line in self.ctl("spawn", "launchctl", "list").splitlines():
            m = re.match(r"(\d+)\s+\S+\s+UIKitApplication:([\w.-]+)\[", line)
            if m:
                found[m.group(2)] = int(m.group(1))
        return found

    def front(self):
        """The app in front, or None for the home screen: the one the system gave the foreground's priority."""
        apps = self.apps()
        if not apps:
            return None
        pids = {pid: app for app, pid in apps.items()}
        listed = run_tool(["ps", "-o", "pid=,pri=", "-p", ",".join(map(str, pids))], check=False)
        for line in listed.splitlines():
            pid, priority = map(int, line.split())
            if priority >= 40 and pids[pid] in (SETTINGS, SAFARI):
                return pids[pid]
        return None

    def settings_page(self):
        """Settings at the top of its first page, through simctl. A new process takes about 4 s to draw
        that page, so one that already shows it is only brought to the front."""
        words = ("General", "Accessibility") if self.inner else ("Settings", "Apple Account", "General")
        first = lambda: self.shows(*words)  # noqa: E731
        if SETTINGS in self.apps():
            self.ctl("launch", SETTINGS)
            try:
                until(first, "Settings' first page", timeout=1.2)
                return
            except Fail:
                pass
        self.ctl("launch", SETTINGS, flags=["--terminate-running-process"])
        until(first, "Settings' first page", timeout=15)

    def browse(self, fragment=""):
        """The script's page loaded in Safari, through simctl."""
        path, mark = self.page.fresh(), self.page.mark()
        self.ctl("openurl", self.link(path) + fragment)
        until(lambda: self.page.since(mark, ["load"]), "the page loaded in Safari", timeout=15)
        until(lambda: self.front() == SAFARI, "Safari in front")
        time.sleep(0.5)
        return self.page.mark()

    def link(self, path):
        return f"http://127.0.0.1:{self.page.port}{path}"

    def focus(self, mark):
        """Taps the page's field, found from where a tap on the page landed."""
        x, y = self.width // 2, self.height // 2
        for last in (False, False, True):
            self.simee("tap", x=x, y=y)
            touch = until(lambda: self.page.since(mark, ["touchstart"]), "a tap on the page")[-1]
            fx, fy = self.page.field_at(touch, x, y, touch["ratio"])
            # Two taps close together are a double tap to Safari on an iPhone Duo's inner screen.
            time.sleep(0.6)
            self.simee("tap", x=fx, y=fy)
            try:
                until(lambda: self.page.since(mark, ["focus"]), "the page's field focused", timeout=1.5)
                return
            except Fail:
                # Safari's bars may still have been moving the page between the two taps.
                if last:
                    raise

    def state(self, name):
        """A notification's state in the device, as notifyutil prints it."""
        return self.ctl("spawn", "notifyutil", "-g", name).split()[-1]

    def close(self):
        self.reader.kill()
        self.ctl("status_bar", "clear", check=False)
        self.ctl("ui", "appearance", "light", check=False)
        self.ctl("terminate", SAFARI, check=False)


def bitmap(path):
    """(width, height, rows of BGRA bytes from the top) of a 24-bit or 32-bit BMP."""
    with open(path, "rb") as f:
        raw = f.read()
    start = int.from_bytes(raw[10:14], "little")
    width, height = (int.from_bytes(raw[a : a + 4], "little", signed=True) for a in (18, 22))
    depth = int.from_bytes(raw[28:30], "little")
    require(depth in (24, 32), f"read back: {path} has {depth} bits a pixel")
    row = (width * depth // 8 + 3) // 4 * 4
    lines = [raw[start + y * row : start + (y + 1) * row] for y in range(abs(height))]
    if depth == 24:
        lines = [b"".join(line[x : x + 3] + b"\xff" for x in range(0, width * 3, 3)) for line in lines]
    return width, abs(height), lines if height < 0 else lines[::-1]


def nodes(frame):
    """Every node of an observe frame."""
    stack = list(frame["windows"])
    while stack:
        n = stack.pop()
        if isinstance(n, dict):
            if "bounds" in n and "key" in n:
                yield n
            stack += [v for v in n.values() if isinstance(v, (dict, list))]
        elif isinstance(n, list):
            stack += n


def moved(before, after):
    """How far up the words both screens show went, in pixels; 0 when they share none. A word is one
    that each screen shows once, so that no icon or search field misread for a letter counts. Where some
    moved, those that stayed (the pane beside the one scrolled) don't count."""

    def once(lines):
        seen = [t[0] for t in lines]
        return {t[0]: t[2] for t in lines if len(t[0]) > 3 and t[2] > 300 and seen.count(t[0]) == 1 and "Search" not in t[0]}

    old, new = once(before), once(after)
    ups = [old[t] - new[t] for t in old if t in new]
    ups = [u for u in ups if abs(u) > 5] or ups
    return statistics.median(ups) if ups else 0


def plist(data):
    """An old-style or XML property list as JSON, through plutil."""
    done = subprocess.run(["plutil", "-convert", "json", "-r", "-o", "-", "-"], input=data, capture_output=True, timeout=30)
    if done.returncode:
        raise Fail(f"read back: plutil: {done.stdout.decode()[:200]}")
    return json.loads(done.stdout)


@rows("observe", "observe")
def observe(d):
    d.settings_page()
    frame = d.simee("observe")
    have = {v for n in nodes(frame) for v in (n.get("label"), n.get("value")) if v}
    seen = [t[0] for t in d.text() if t[0] in ("General", "Accessibility", "Camera", "Siri", "Apple Account")]
    require(len(seen) >= 3, f"read back: the screen shows only {seen}")
    missing = [t for t in seen if not any(t in v for v in have)]
    require(not missing, f"the screen shows {missing}, observe doesn't")


@rows("listDevices", "devices")
def list_devices(d):
    want = json.loads(run_tool([d.xcrun, "simctl", "list", "devices", "-j"]))["devices"]
    want = {x["udid"]: (x["name"], x["state"]) for group in want.values() for x in group}
    listed = d.simee("devices", _device=False, platform="ios")
    got = {x["udid"]: (x["name"], x["state"]) for x in listed if x["udid"] in want}
    require(got == want, f"read back: simctl lists {len(want)} devices, devices {len(got)} of them alike")


@rows("listDeviceImages --platform ios", "runtimes, device_types")
def images(d):
    want = json.loads(run_tool([d.xcrun, "simctl", "list", "-j", "runtimes"]))["runtimes"]
    got = {r["identifier"] for r in d.simee("runtimes", _device=False, platform="ios")}
    require({r["identifier"] for r in want} == got, "read back: simctl lists other runtimes")
    want = json.loads(run_tool([d.xcrun, "simctl", "list", "-j", "devicetypes"]))["devicetypes"]
    got = {t["identifier"] for t in d.simee("device_types", _device=False, platform="ios")}
    require({t["identifier"] for t in want} == got, "read back: simctl lists other device types")


@rows("pressButton --button home", "button")
def home(d):
    d.settings_page()
    d.simee("button", button="home")
    until(lambda: d.front() is None, "no app in front")


@rows("launchApp --appId com.apple.Preferences", "launch")
def launch(d):
    d.ctl("terminate", SETTINGS, check=False)
    d.simee("launch", bundle_id=SETTINGS)
    until(lambda: d.front() == SETTINGS and d.shows("General"), "Settings in front")


@rows("hitTest --x 200 --y 300", "hit_test")
def hit(d):
    d.settings_page()
    # Settings puts a banner above the list when it likes, which moves it: only an answer about a word
    # that was in the same place before and after the call says anything.
    for _ in range(5):
        x, y = until(lambda: d.word("General"), "General on the screen")
        node = d.simee("hit_test", x=round(x), y=round(y)).get("node") or {}
        after = d.word("General")
        if after and abs(after[1] - y) < 10:
            break
    else:
        raise Fail("General never stayed in one place")
    require("General" in (node.get("label") or "") + (node.get("value") or ""), f"the screen shows General there, hit_test {node.get('label')}")


@rows('tapOn --selector {"text":"General"}', "tap (`selector`)")
def tap_on(d):
    d.settings_page()
    # The page beside the list is General's already.
    row, inside = ("Accessibility", "VoiceOver") if d.inner else ("General", "About")
    d.simee("tap", selector={"text": row}, search_ms=3000)
    until(lambda: d.shows(inside), f"the {row} page")


@rows("launchApp --appId com.apple.Preferences --coldBoot true", "launch (`restart`)")
def cold(d):
    d.settings_page()
    before = d.apps()[SETTINGS]
    d.simee("launch", bundle_id=SETTINGS, restart=True)
    until(lambda: d.apps().get(SETTINGS, before) != before and d.front() == SETTINGS, "Settings in front in a new process")


def scrolled(d, y1, y2):
    # Over the list, not the page beside it.
    x = d.width // (6 if d.inner else 2)
    # Above the search field at the bottom of an iPhone Duo's shorter screens.
    y1, y2 = (min(y, d.height - 350) for y in (y1, y2))
    d.simee("swipe", x1=x, y1=y1, x2=x, y2=y2, duration_ms=300)
    time.sleep(0.8)
    return d.text()


@rows("swipeOn --direction up", "swipe (`direction`)")
def swipe(d):
    d.settings_page()
    before = d.text()
    d.simee("swipe", direction="up")
    time.sleep(0.8)
    after = d.text()
    up = moved(before, after)
    # An iPhone Duo's outer screen is short enough for a swipe to bring all new rows.
    rows_seen = [{t[0] for t in lines} for lines in (before, after)]
    past = [("General" in seen, "Privacy & Security" in seen) for seen in rows_seen] == [(True, False), (False, True)]
    require(up > 200 or past, f"read back: the list moved up {up:.0f} px")


@rows('swipeAt --from {"x":200,"y":300} --to {"x":200,"y":600}', "swipe")
def swipe_at(d):
    d.settings_page()
    before = scrolled(d, 1900, 1200)
    up = moved(before, scrolled(d, 1000, 1600))
    require(up < -200, f"read back: the list moved down {-up:.0f} px")


@rows("tapAt --x 50 --y 50 --coordinateSpace percent", "tap")
def tap_at(d):
    mark = d.browse()
    d.simee("tap", x=d.width // 2, y=d.height // 2)
    touch = until(lambda: d.page.since(mark, ["touchstart"]), "the page touched")[0]
    x = touch["touches"][0][0] * touch["ratio"]
    require(abs(x - d.width / 2) < 6, f"read back: the page was touched at x {x:.0f}, not {d.width / 2:.0f}")


def paths(d, mark):
    """Each touch event's points in screen pixels, x exact and y from the page's own top."""
    events = until(lambda: d.page.since(mark, ["touchend"]) and d.page.since(mark, ["touchstart", "touchmove"]), "touches on the page")
    time.sleep(0.2)
    return [[(x * e["ratio"], y * e["ratio"]) for x, y in e["touches"]] for e in events]


@rows("pinchOn --direction out", "pinch")
def pinch(d):
    mark = d.browse()
    d.simee("pinch", direction="out")
    apart = [abs(p[0][0] - p[1][0]) + abs(p[0][1] - p[1][1]) for p in paths(d, mark) if len(p) == 2]
    require(len(apart) > 2 and all(a <= b + 1 for a, b in zip(apart, apart[1:])) and apart[-1] > apart[0] + 60, f"read back: the fingers were {[round(a) for a in apart]} px apart")


@rows("multiTouch --action tap --fingers 2 --x 50 --y 50 --coordinateSpace percent", "multi_touch")
def multi_touch(d):
    mark = d.browse()
    d.simee("multi_touch", action="tap", fingers=2, x=d.width // 2, y=d.height // 2)
    two = [p for p in paths(d, mark) if len(p) == 2]
    require(two, "read back: the page saw no two fingers")
    middle = (two[0][0][0] + two[0][1][0]) / 2
    require(abs(middle - d.width / 2) < 6, f"read back: the fingers were about x {middle:.0f}")


@rows('dragPath --points [{"x":30,"y":60},{"x":50,"y":50},{"x":70,"y":60}] --coordinateSpace percent --holdMs 200', "drag_path")
def drag(d):
    mark = d.browse()
    want = [(0.3, 0.6), (0.5, 0.5), (0.7, 0.6)]
    d.simee("drag_path", points=[{"x": round(a * d.width), "y": round(b * d.height)} for a, b in want], hold_ms=200)
    seen = [p[0] for p in paths(d, mark) if len(p) == 1]
    require(len(seen) > 5, f"read back: the page saw {len(seen)} moves")
    top = min(seen, key=lambda p: p[1])
    rise = 0.1 * d.height
    ok = abs(seen[0][0] - 0.3 * d.width) < 12 and abs(seen[-1][0] - 0.7 * d.width) < 30 and abs(top[0] - d.width / 2) < 30
    require(ok and abs(seen[0][1] - top[1] - rise) < 30, f"read back: the finger went {[tuple(map(round, p)) for p in (seen[0], top, seen[-1])]}")


@rows('snapshotOf --rectangle {"left":16,"top":100,"right":386,"bottom":300}', "screenshot (cropped by the caller)")
def snapshot_of(d):
    d.settings_page()
    time.sleep(0.5)
    shot, flat = os.path.join(d.tmp, "simee.png"), os.path.join(d.tmp, "simee.bmp")
    d.simee("screenshot", path=shot)
    run_tool(["sips", "-s", "format", "bmp", shot, "--out", flat])
    want, got = d.picture(), bitmap(flat)
    require(want[:2] == got[:2], f"read back: simctl's picture is {want[:2]}, simee's {got[:2]}")
    left, right = 16 * 3 * 4, 386 * 3 * 4
    off = [abs(a - b) for y in range(300, 900, 10) for a, b in zip(want[2][y][left:right:16], got[2][y][left:right:16])]
    require(sum(off) / len(off) < 6, f"read back: the rectangle differs from simctl's by {sum(off) / len(off):.1f} of 255")


@rows("keyboard --action detect", "keyboard")
def keyboard(d):
    d.settings_page()
    require(d.simee("keyboard")["shown"] is False, "a keyboard is reported in Settings, which shows none")
    # With a hardware keyboard the screen shows none, and simctl can't say whether there is one.
    d.simee("hardware_keyboard", on=False)
    d.focus(d.browse())
    until(lambda: d.shows("space") or d.shows("123"), "a keyboard on the screen")
    require(d.simee("keyboard")["shown"] is True, "the screen shows a keyboard, keyboard doesn't")


@rows("terminateApp --appId com.apple.Preferences", "terminate")
def terminate(d):
    d.settings_page()
    d.simee("terminate", bundle_id=SETTINGS)
    until(lambda: SETTINGS not in d.apps(), "no Settings process")


@rows("homeScreen", "button (`home`)")
def home_screen(d):
    d.browse()
    d.simee("button", button="home")
    until(lambda: d.front() is None, "no app in front")


@rows("listApps", "apps")
def list_apps(d):
    want = set(plist(d.ctl("listapps", binary=True)))
    listed = d.simee("apps", all=True)
    listed = listed["apps"] if isinstance(listed, dict) else listed
    got = {a if isinstance(a, str) else a["bundle_id"] for a in listed}
    require(got == want, f"read back: simctl lists {len(want)} apps, apps {len(got)}; they differ in {sorted(got ^ want)[:4]}")


@rows("getDeviceState", "info")
def device_state(d):
    info = d.simee("info")["device"]
    want = json.loads(run_tool([d.xcrun, "simctl", "list", "devices", "-j", d.udid]))["devices"]
    mine = next(x for group in want.values() for x in group if x["udid"] == d.udid)
    want = (mine["udid"], mine["name"], mine["state"], mine["deviceTypeIdentifier"])
    got = tuple(info[k] for k in ("udid", "name", "state", "device_type_id"))
    require(got == want, f"simctl says {want}, info {got}")


@rows("getDeepLinks --appId com.apple.mobilesafari", "app_info")
def deep_links(d):
    with open(os.path.join(d.ctl("get_app_container", SAFARI).strip(), "Info.plist"), "rb") as f:
        types = plistlib.load(f).get("CFBundleURLTypes", [])
    want = {s for t in types for s in t.get("CFBundleURLSchemes", [])}
    said = json.dumps(d.simee("app_info", bundle_id=SAFARI))
    missing = [s for s in want if f'"{s}"' not in said]
    require(want and not missing, f"read back: the app's Info.plist has {missing[:4]}, app_info doesn't")


@rows("getAppPermissions --appId com.apple.mobilesafari", "privacy (`read`)")
def permissions(d):
    for action, want in (("grant", "granted"), ("revoke", "denied")):
        d.ctl("privacy", action, "photos", SAFARI)
        said = json.dumps(d.simee("privacy", action="read", service="photos", bundle_id=SAFARI))
        require(want in said, f"simctl privacy {action} photos, then privacy read: {said[:200]}")
    d.ctl("privacy", "reset", "photos", SAFARI)


@rows("shake", "shake")
def shake(d):
    # Text typed in a field, then a shake: iOS offers to undo it.
    d.focus(d.browse())
    mark = d.page.mark()
    d.simee("type", text="simee")
    until(lambda: d.page.since(mark, ["input"]), "text typed into the field")
    d.simee("shake")
    x, y = until(lambda: d.word("Undo Typing") or d.word("Undo"), "the offer to undo")
    d.simee("tap", x=x, y=y)


@rows("clipboard --action copy --text simee", "clipboard_set")
def copy(d):
    text = f"simee {time.time_ns()}"
    d.simee("clipboard_set", text=text)
    require(d.ctl("pbpaste") == text, "read back: simctl pbpaste has other text")


@rows("clipboard --action get", "clipboard_get")
def paste(d):
    text = f"simctl {time.time_ns()}"
    subprocess.run([d.xcrun, "simctl", "pbcopy", d.udid], input=text.encode(), timeout=30, check=True)
    got = d.simee("clipboard_get")
    require(got["text"] == text, f"clipboard_get answers {got}, simctl pbcopy put {text}")


@rows("biometricAuth --action enroll --modality face", "biometric (`enroll`)")
def enroll(d):
    changed = "com.apple.BiometricKit.enrollmentChanged"
    d.ctl("spawn", "notifyutil", "-s", changed, "0")
    d.simee("biometric", action="enroll", face=True)
    require(d.state(changed) == "1", "read back: the device's enrollment state isn't 1")


@rows("biometricAuth --action match --modality face", "biometric (`match`)")
def match(d):
    d.simee("biometric", action="match", face=True)
    raise NotRead("nothing on a fresh simulator asks for a face, so nothing shows whether it was taken")


@rows("statusBar --action override --time 9:41 --batteryLevel 100", "status_bar")
def status_bar(d):
    d.ctl("status_bar", "clear")
    d.simee("status_bar", time="9:41", battery_level=100, battery_state="charged")
    until(lambda: d.shows("9:41"), "9:41 on the status bar")
    listed = d.ctl("status_bar", "list")
    require(re.search(r"Battery Level: 100", listed), f"read back: simctl lists {' '.join(listed.split())[-200:]}")


@rows("statusBar --action clear", "clear_status_bar")
def clear(d):
    d.ctl("status_bar", "override", "--time", "9:41")
    d.simee("clear_status_bar")
    until(lambda: not d.shows("9:41") or time.strftime("%-H:%M") == "9:41", "9:41 gone")
    require("9:41" not in d.ctl("status_bar", "list"), "read back: simctl still lists the override")


@rows("wakeAndUnlock", "wake_and_unlock")
def wake(d):
    d.simee("button", button="lock")
    until(lambda: d.state("com.apple.springboard.lockstate") == "1", "the device locked")
    d.simee("wake_and_unlock")
    until(lambda: d.state("com.apple.springboard.lockstate") == "0", "the device unlocked")
    require(d.state("com.apple.springboard.hasBlankedScreen") == "0", "read back: the screen is blank")


@rows('setDeviceState --location {"mode":"static","latitude":37.422,"longitude":-122.084}', "location")
def location(d):
    lat = round(37.422 + (time.time_ns() // 1000 % 900) / 100_000, 5)
    d.ctl("privacy", "grant", "location", SAFARI)
    d.simee("location", latitude=lat, longitude=-122.084)
    mark = d.page.mark()
    d.browse("#where")
    allow = d.word("Allow") or d.word("Allow Once")
    if allow:
        d.simee("tap", x=round(allow[0]), y=round(allow[1]))

    def there():
        return any(e.get("at") and abs(e["at"][0] - lat) < 1e-4 and abs(e["at"][1] + 122.084) < 1e-4 for e in d.page.since(mark, ["where"]))

    until(there, "the place in a page's geolocation", timeout=10)


def theme(d, mode):
    d.ctl("ui", "appearance", "light" if mode == "dark" else "dark")
    d.simee("appearance", mode=mode)
    require(d.ctl("ui", "appearance").strip() == mode, "read back: simctl says the other appearance")


@rows("displayConfig --theme dark", "appearance")
def dark(d):
    theme(d, "dark")


@rows("displayConfig --theme light", "appearance")
def light(d):
    theme(d, "light")


@rows("accessibility", "accessibility (`voiceover`)")
def accessibility(d):
    if "voiceover" not in d.simee.help["accessibility"]["params"]:
        raise NoMethod("`accessibility` has no VoiceOver (#4753)")

    def runs():
        return re.search(r"^\d+\s.*com\.apple\.VoiceOverTouch$", d.ctl("spawn", "launchctl", "list"), re.M) is not None

    require(d.simee("accessibility")["fields"]["voiceover"]["value"] is runs() is False, "VoiceOver is reported on, launchctl lists no process of it")
    try:
        d.simee("accessibility", voiceover=True)
        until(runs, "VoiceOver's process")
        require(d.simee("accessibility")["fields"]["voiceover"]["value"] is True, "VoiceOver runs, accessibility says it doesn't")
    finally:
        d.simee("accessibility", voiceover=False)
    until(lambda: not runs(), "VoiceOver's process gone")
    d.dismiss_gestures()


@rows("systemAlerts --action get", "system_alert")
def alerts(d):
    require(d.simee("system_alert")["alert"] is None, "an alert is reported before there is one")
    d.ctl("privacy", "reset", "location", SAFARI)
    d.browse("#where")
    until(lambda: d.shows("Allow Once"), "Safari's location prompt", timeout=8)
    alert = d.simee("system_alert")["alert"]
    require(alert and "Safari" in alert["title"], f"the prompt is on screen, simee says {alert}")
    require(any("Once" in b["label"] for b in alert["buttons"]), f"no Allow Once among {alert['buttons']}")
    x, y = next(d.word(t[0]) for t in d.text() if t[0].startswith("Don") and t[0].endswith("Allow"))
    d.simee("tap", x=round(x), y=round(y))
    until(lambda: not d.shows("Allow Once"), "the prompt gone")


@rows("getLogs --appId com.apple.Preferences --maxLines 20", "logs")
def logs(d):
    d.settings_page()
    said = d.ctl("spawn", "log", "show", "--last", "10s", "--style", "ndjson", "--predicate", 'process == "Preferences"')
    want = {json.loads(line).get("eventMessage") for line in said.splitlines() if line.startswith("{")} - {None, ""}
    lines = d.simee("logs", last="15s", predicate='process == "Preferences"')
    text = "\n".join(lines["lines"] if isinstance(lines, dict) else lines)
    found = sum(1 for m in want if m.splitlines()[0] in text)
    require(want and found >= len(want) * 0.9, f"read back: `log show` has {len(want)} messages of Settings, {found} of them answered")


def notifications(d):
    """Whether Notification Center is down: the date over its large clock."""
    return d.shows(time.strftime("%a %b %-d"))


@rows("systemTray --action open", "global_action (`notifications`)")
def tray_open(d):
    d.settings_page()
    d.simee("global_action", action="notifications")
    try:
        until(lambda: notifications(d), "Notification Center over Settings")
    finally:
        # It covers what the next rows look at, and no link opens under it.
        d.simee("button", button="home")


@rows("systemTray --action close", "global_action (`home`)")
def tray_close(d):
    d.settings_page()
    d.simee("global_action", action="notifications")
    until(lambda: notifications(d), "Notification Center to start from")
    d.simee("global_action", action="home")
    until(lambda: not notifications(d) and d.shows("General"), "Notification Center gone")


@rows("openLink --url https://example.com", "open_url")
def open_link(d):
    d.ctl("terminate", SAFARI, check=False)
    # The script's own page, not example.com: its server says whether Safari asked for it.
    path = d.page.fresh()
    d.simee("open_url", url=d.link(path))
    until(lambda: d.page.visited(path) and d.front() == SAFARI, "the link loaded by Safari in front", timeout=10)


def turned(d, mark, landscape):
    wide = landscape is not d.inner
    until(lambda: any((e["w"] > e["h"]) is wide for e in d.page.since(mark, ["resize"])), f"the page {'wider than tall' if wide else 'taller than wide'}")


@rows("rotate --orientation landscape", "rotate")
def landscape(d):
    d.simee("rotate", orientation="portrait")
    mark = d.browse()
    d.simee("rotate", orientation="landscape-right")
    turned(d, mark, True)


@rows("rotate --orientation portrait", "rotate")
def portrait(d):
    mark = d.browse()
    d.simee("rotate", orientation="landscape-right")
    mark = d.page.mark()
    d.simee("rotate", orientation="portrait")
    turned(d, mark, False)


@rows("videoRecording --action start", "record_start")
def record_start(d):
    d.settings_page()
    started = d.simee("record_start")
    d.recording_id, d.recording = started["id"], recording_dir(started)
    scrolled(d, 1900, 700)
    scrolled(d, 700, 1900)
    until(lambda: recording_segments(d.recording), "a video segment on disk", timeout=8)


@rows("videoRecording --action stop", "record_stop, recording_export")
def record_stop(d):
    require(d.recording, "no recording was started")
    d.simee("record_stop", id=d.recording_id)
    recording_plays(d)
    stopped = len(recording_segments(d.recording))
    scrolled(d, 1900, 1200)
    require(len(recording_segments(d.recording)) == stopped, "read back: it still records")


@rows("captureAudio --seconds 1", "audio_capture_start, audio_capture_stop")
def audio(d):
    wav = os.path.join(d.tmp, f"audio-{time.time_ns()}.wav")
    d.browse("#tone")
    d.simee("tap", x=d.width // 2, y=d.height // 2)
    time.sleep(0.5)
    started = d.simee("audio_capture_start", path=wav, mute=True)
    time.sleep(1.5)
    d.simee("audio_capture_stop", _device=False, capture_id=started["capture_id"])
    seconds, peak, hz = drain_pcm(wav)
    require(seconds > 0.8 and peak > 0.01 and 950 < hz < 1050, f"read back: the WAV has {seconds:.1f} s, peak {peak:.3f}, {hz:.0f} Hz; the page played 1000 Hz")


@rows("deviceSnapshot --action capture --snapshotName simee-harness --includeAppData false", "device_snapshot")
def snapshot(d):
    look = lambda: (d.ctl("ui", "appearance").strip(), d.ctl("ui", "content_size").strip())  # noqa: E731
    d.ctl("ui", "appearance", "light")
    size = look()[1]
    try:
        with contextlib.suppress(Fail):  # one an interrupted run left
            d.simee("device_snapshot", action="delete", name="simee-harness")
        d.simee("device_snapshot", action="capture", name="simee-harness", app_data=False)
        d.ctl("ui", "appearance", "dark")
        d.ctl("ui", "content_size", "extra-extra-large")
        d.simee("device_snapshot", action="restore", name="simee-harness")
        d.simee("device_snapshot", action="delete", name="simee-harness")
        require(look() == ("light", size), f"read back: simctl says {look()}, not light and {size}")
    finally:
        d.ctl("ui", "appearance", "light")
        d.ctl("ui", "content_size", size)


@rows("recentApps", "global_action (`recents`)")
def recents(d):
    d.settings_page()

    def size():
        """The width of a line and the height between two rows, None for one that isn't whole on the screen."""
        lines = {t[0]: t for t in d.text()}
        gap = abs(lines["General"][2] - lines["Camera"][2]) if {"General", "Camera"} <= set(lines) else None
        return lines["Apple Account"][3] if "Apple Account" in lines else None, gap

    before = size()
    d.simee("global_action", action="recents")

    def card():
        return any(b and a and a < b * 0.9 for b, a in zip(before, size()))

    until(card, "Settings as a card smaller than the screen")
    d.simee("button", button="home")
