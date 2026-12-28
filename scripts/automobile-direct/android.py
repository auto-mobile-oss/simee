"""The Android rows of scripts/automobile-direct.py: scripts/automobile-harness-android.sh's list, each
call made to simee and its effect read with the real adb (dumpsys, settings, content, the picture),
which simee itself can't reach under the gate."""

import array
import contextlib
import json
import os
import re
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
SETTINGS, LAUNCHER = "com.android.settings", "nexuslauncher"
BROWSER = "com.android.chrome"
PIN = "7391"


class Device:
    """The device, the read-back side: everything here is the real adb."""

    platform = "android"

    def __init__(self, serial, simee, page, tmp):
        self.serial, self.simee, self.page, self.tmp = serial, simee, page, tmp
        self.adb = os.environ.get("SIMEE_GATE_REAL_ADB") or "adb"
        self.recording = self.recording_id = None
        # Awake, unlocked and upright, whatever an interrupted run left.
        self.sh(f"locksettings clear --old {PIN}", check=False)
        self.sh("settings put system user_rotation 0; settings put system accelerometer_rotation 1; cmd statusbar collapse")
        self.sh(f"echo '_ --disable-fre' > /data/local/tmp/chrome-command-line; am set-debug-app --persistent {BROWSER}")
        # New in API 33: older images have no such permission to grant.
        self.sh(f"pm grant {BROWSER} android.permission.POST_NOTIFICATIONS", check=False)
        until(self.unlocked, "a device with no lock screen to start from", timeout=15, every=0.5)

    def sh(self, command, check=True):
        return run_tool([self.adb, "-s", self.serial, "shell", command], check=check)

    def emu(self, *words):
        return run_tool([self.adb, "-s", self.serial, "emu", *words])

    def top(self):
        """The resumed activity, `package/.Activity`."""
        # Android 11 says `mResumedActivity: `.
        m = re.search(r"(?:topResumedActivity=|mResumedActivity: )ActivityRecord\{\S+ \S+ (\S+)", self.sh("dumpsys activity activities"))
        return m.group(1) if m else ""

    def home_state(self):
        """What the launcher says it shows: Normal, Overview, AllApps."""
        m = re.search(r"^\s*mState:(\S+)", self.sh("dumpsys activity com.google.android.apps.nexuslauncher"), re.M)
        return m.group(1) if m else ""

    def settings_page(self, action=None):
        """Settings freshly started at its first page (or `action`'s), through adb."""
        what = f"-a {action}" if action else f"-n {SETTINGS}/.Settings"
        self.sh(f"am force-stop {SETTINGS}; am start -W {what}")
        until(lambda: self.top().startswith(SETTINGS), "Settings in front")

    def browse(self):
        """The script's page loaded in the device's browser, its first-run screens left out."""
        path, mark = self.page.fresh(), self.page.mark()
        self.sh(f"am start -W -a android.intent.action.VIEW -d {self.link(path)} {BROWSER}")
        until(lambda: self.page.since(mark, ["load"]), "the page loaded in the browser", timeout=10)
        return mark

    def link(self, path):
        """The page's address as the guest sees the host."""
        return f"http://10.0.2.2:{self.page.port}{path}"

    def picture(self):
        """The screen as rows of RGBA (`screencap`'s raw form: width, height, format, color space)."""
        raw = run_tool([self.adb, "-s", self.serial, "exec-out", "screencap"], binary=True)
        width, height = int.from_bytes(raw[0:4], "little"), int.from_bytes(raw[4:8], "little")
        data = raw[len(raw) - width * height * 4 :]
        return [data[y * width * 4 : (y + 1) * width * 4] for y in range(height)]

    def still(self):
        """A picture two reads agree on: nothing is animating."""
        last = self.picture()
        for _ in range(20):
            now = self.picture()
            if now == last:
                return now
            last = now
        return last

    def motions(self):
        """The last motion events the guest's input dispatcher took, as (action, [(x, y), ..])."""
        out = []
        for line in self.sh("dumpsys input").splitlines():
            m = re.search(r"MotionEvent\(.*action=([A-Z_]+).*pointers=\[(.*?)\]\)", line)
            if m:
                out.append((m.group(1), [(float(x), float(y)) for x, y in re.findall(r"\((-?[\d.]+), (-?[\d.]+)\)", m.group(2))]))
        return out

    def accelerometer(self):
        """The newest accelerometer events the guest's sensor service delivered."""
        dump = self.sh("dumpsys sensorservice")
        if re.search(r"Recent Sensor events:\s*\nActive sensors:", dump):
            raise NotRead("the guest's sensor service keeps no events (API 30)")
        block = dump.split("Goldfish 3-axis Accelerometer: last", 1)
        if len(block) < 2:
            return []
        rows = []
        for line in block[1].splitlines()[1:]:
            m = re.match(r"\s*\d+ \(ts=[\d.]+, wall=\S+\) (\S+), (\S+), (\S+),", line)
            if not m:
                break
            rows.append(tuple(float(v) for v in m.groups()))
        return rows

    def console_sensor(self, name):
        m = re.search(rf"{name} = (\S+)", self.emu("sensor", "get", name))
        return [float(v) for v in m.group(1).split(":")] if m else []

    def fetch_ms(self, size=60_000):
        """How long the guest takes to fetch `size` bytes from the host, timed in the guest."""
        get = f"printf 'GET /bytes/{size} HTTP/1.0\\r\\n\\r\\n' | nc -w 20 10.0.2.2 {self.page.port} | wc -c"
        # Android 11's nc often drops the end of an answer its kernel has in full: ask again.
        for _ in range(8):
            start, got, end = self.sh(f"date +%s%N; {get}; date +%s%N").split()
            if int(got) >= size:
                break
        require(int(got) >= size, f"read back: the guest fetched {got} of {size} bytes")
        return (int(end) - int(start)) / 1e6

    def unlocked(self):
        self.sh("input keyevent WAKEUP; wm dismiss-keyguard")
        return "mIsShowing=false" in self.sh("dumpsys window policy")

    def dump(self):
        """What uiautomator reads: the device has one UiAutomation connection, so simee's reader gives it up first."""
        self.simee("observe_stop")
        self.sh("uiautomator dump /sdcard/simee-direct.xml")
        return self.sh("cat /sdcard/simee-direct.xml; rm /sdcard/simee-direct.xml")

    def close(self):
        self.sh("rm -f /data/local/tmp/chrome-command-line; am clear-debug-app", check=False)
        self.sh("cmd statusbar collapse; am force-stop com.google.android.apps.maps; input keyevent WAKEUP HOME", check=False)


def nodes(frame):
    """Every node of an observe frame."""
    stack = [w for w in frame["windows"]]
    while stack:
        n = stack.pop()
        if isinstance(n, dict):
            if "bounds" in n and "key" in n:
                yield n
            stack += [v for v in n.values() if isinstance(v, (dict, list))]
        elif isinstance(n, list):
            stack += n


def labeled(frame, text):
    """The node whose label or value is `text`, else a Fail."""
    for n in nodes(frame):
        if text in (n.get("label"), n.get("value")):
            return n
    raise Fail(f"observe has no node that says `{text}`")


def middle(node):
    b = node["bounds"]
    return b["x"] + b["width"] / 2, b["y"] + b["height"] / 2


@rows("observe", "observe")
def observe(d):
    d.settings_page()
    frame = d.simee("observe")
    app = (frame.get("primary_window") or {}).get("app")
    require(app == SETTINGS, f"observe says {app} is in front, dumpsys says {d.top()}")
    size = re.search(r"cur=(\d+)x(\d+)", d.sh("dumpsys window displays")).groups()
    require((frame["displays"][0]["width"], frame["displays"][0]["height"]) == tuple(map(int, size)), "observe's display isn't the guest's size")
    want = {t for t in re.findall(r' text="([^"&]+)"', d.dump())}
    have = {v for n in nodes(frame) for v in (n.get("label"), n.get("value")) if v}
    require(len(want) >= 3 and want <= have, f"uiautomator reads {sorted(want - have)[:4]}, observe doesn't")


@rows("listDevices", "devices")
def list_devices(d):
    listed = d.simee("devices", _device=False, platform="android")
    mine = [x for x in listed if x["state"] == "Booted" and x["udid"] == d.emu("avd", "name").splitlines()[0].strip()]
    require(len(mine) == 1, "devices doesn't list this device as booted")


@rows("pressButton --button home", "button")
def home(d):
    d.settings_page()
    d.simee("button", button="home")
    until(lambda: LAUNCHER in d.top(), "the launcher in front")


@rows("swipeOn --direction up", "swipe (`direction`)")
def swipe(d):
    d.settings_page()
    before = d.still()
    d.simee("swipe", direction="up")
    # Most of a page, so too few rows stay to measure a shift by: the last touches the dispatcher kept, and that the page changed.
    ys = [points[0][1] for _, points in d.motions() if points]
    require(ys and ys[0] - ys[-1] > 200, f"read back: the finger moved up from {ys[:1]} to {ys[-1:]}")
    require(d.still() != before, "read back: the page changed")


@rows("tapAt --x 540 --y 1200", "tap")
def tap(d):
    d.settings_page()
    before = d.top()
    x, y = middle(labeled(d.simee("observe"), "Network & internet"))
    d.simee("tap", x=x, y=y)
    until(lambda: d.top().startswith(SETTINGS) and d.top() != before, "the tapped page in front")


@rows("launchApp --appId com.android.settings", "launch")
def launch(d):
    d.sh(f"input keyevent HOME; am force-stop {SETTINGS}")
    until(lambda: LAUNCHER in d.top(), "the launcher in front")
    d.simee("launch", bundle_id=SETTINGS)
    until(lambda: d.top().startswith(SETTINGS), "Settings in front")


def rotation(d):
    return int(re.search(r"^\s*mRotation=(\d)", d.sh("dumpsys window displays"), re.M).group(1))


@rows("rotate --orientation landscape --lockOrientation true", "rotate")
def landscape(d):
    d.settings_page()
    d.simee("rotate", lock=True, user_rotation=1)
    until(lambda: rotation(d) == 1, "the display turned to landscape")
    require(d.sh("settings get system accelerometer_rotation").strip() == "0", "read back: auto-rotate isn't locked")


@rows("rotate --orientation portrait", "rotate")
def portrait(d):
    d.sh("settings put system accelerometer_rotation 0; settings put system user_rotation 1")
    until(lambda: rotation(d) == 1, "landscape to start from")
    try:
        d.simee("rotate", user_rotation=0)
        until(lambda: rotation(d) == 0, "the display turned to portrait")
    finally:
        d.sh("settings put system user_rotation 0; settings put system accelerometer_rotation 1")


@rows("pressButton --button back", "button")
def back(d):
    d.settings_page()
    first = d.top()
    d.sh("am start -W -a android.settings.WIFI_SETTINGS")
    until(lambda: d.top() != first, "a second page in front")
    d.simee("button", button="back")
    until(lambda: d.top() == first, "the first page in front again")


@rows("recentApps", "button (`recents`)")
def recents(d):
    d.settings_page()
    d.simee("button", button="recents")
    until(lambda: d.home_state() == "Overview", "the launcher's overview")


@rows("homeScreen", "button (`home`)")
def home_screen(d):
    d.settings_page()
    # A launcher still busy with the last screen can drop the key.
    try:
        d.sh("input keyevent APP_SWITCH")
        until(lambda: d.home_state() == "Overview", "the overview", timeout=3)
    except Fail:
        d.sh("input keyevent APP_SWITCH")
        until(lambda: d.home_state() == "Overview", "the overview to start from")
    # It says Overview as the animation into it starts, and drops a Home pressed in the next third of
    # a second, adb's as well (API 35).
    time.sleep(1)
    d.simee("button", button="home")
    until(lambda: d.home_state() == "Normal" and LAUNCHER in d.top(), "the home screen")


@rows("listApps", "apps")
def list_apps(d):
    listed = d.simee("apps", all=True)
    names = {a if isinstance(a, str) else a["bundle_id"] for a in (listed if isinstance(listed, list) else listed["apps"])}
    want = {line.removeprefix("package:").strip() for line in d.sh("pm list packages").splitlines() if line}
    require(names == want, f"read back: pm lists {len(want)} packages, apps {len(names)}; they differ in {sorted(names ^ want)[:4]}")


@rows("getDeviceState", "info")
def device_state(d):
    info = d.simee("info")
    w, h = map(int, re.search(r"(\d+)x(\d+)", d.sh("wm size")).groups())
    dpi = int(re.search(r"\d+", d.sh("wm density")).group())
    got = info["profile"]
    require((got["width"], got["height"], got["density"]["value"]) == (w, h, dpi), "read back: wm has another size or density")
    require(info["abis"]["supported"] == d.sh("getprop ro.product.cpu.abilist").strip().split(","), "read back: getprop has other ABIs")
    require(info["running"]["serial"] == d.serial and info["device"]["state"] == "Booted", "info names another device")


@rows("setSensor --sensor light --value [123]", "sensor")
def light(d):
    d.simee("sensor", name="light", values=[123])
    require(d.console_sensor("light") == [123], f"read back: the console reads {d.console_sensor('light')}")


@rows("setSensor --sensor acceleration --value [0,9.8,0]", "sensor")
def acceleration(d):
    # 9.5, not the harness's 9.8: the guest rounds to two places, and 9.8 is what it reads at rest.
    d.simee("sensor", name="acceleration", values=[0, 9.5, 0])
    try:
        until(lambda: d.accelerometer()[-1:] == [(0.0, 9.5, 0.0)], "the guest's accelerometer at 9.5")
    finally:
        d.simee("sensor", name="acceleration", values=[0, 9.80665, 0])


@rows("setSensor --sensor light --reset true", "sensor (`reset`)")
def reset_light(d):
    if "reset" not in d.simee.help["sensor"]["params"]:
        raise NoMethod("`sensor` has no reset (#4750)")
    d.emu("sensor", "set", "light", "77")
    d.simee("sensor", name="light", reset=True)
    require(d.console_sensor("light") == [400], f"read back: the console reads {d.console_sensor('light')}, the device booted with 400")


@rows("shake --duration 500", "shake")
def shake(d):
    d.simee("shake", duration_ms=500)
    seen = until(lambda: [r for r in d.accelerometer() if abs(r[0]) > 15], "the swings in the guest's accelerometer", timeout=2)
    require(any(r[0] > 0 for r in seen) and any(r[0] < 0 for r in seen), "read back: the accelerometer swung one way only")


@rows("clipboard --action copy --text simee", "clipboard_set")
def clipboard(d):
    text = f"simee {time.time_ns()}"
    d.simee("clipboard_set", text=text)
    # The shell has no clipboard command: paste it into the browser's page, which says what its field holds.
    mark = d.browse()
    # A tap while the browser's window still comes up is lost, and its toolbar may still move: ask again.
    def focused():
        d.sh("input tap 360 900; sleep 0.3")
        touches = d.page.since(mark, ["touchstart"])
        if touches:
            x, y = d.page.field_at(touches[-1], 360, 900, 720 / touches[-1]["w"])
            d.sh(f"input tap {x} {y}; sleep 0.3")
        return d.page.since(mark, ["focus"])

    until(focused, "the page's field focused", timeout=8)
    d.sh("input keyevent PASTE")
    until(lambda: any(e["value"] == text for e in d.page.since(mark, ["input"])), "the text pasted into a field")


@rows("biometricAuth --action match --modality fingerprint", "biometric")
def fingerprint(d):
    def prints():
        return json.loads(re.search(r"^(\{.*\"prints\".*\})", d.sh("dumpsys fingerprint"), re.M).group(1))["prints"][0]

    d.sh(f"locksettings set-pin {PIN}")
    try:
        d.simee("biometric", action="enroll", pin=PIN)
        accepted = prints()["accept"]
        d.sh("input keyevent SLEEP")
        time.sleep(1)
        d.sh("input keyevent WAKEUP")
        until(lambda: "mIsShowing=true" in d.sh("dumpsys window policy"), "the lock screen")
        time.sleep(0.5)
        d.simee("biometric", action="match")
        until(lambda: prints()["accept"] > accepted, "a fingerprint the guest accepted")
        until(lambda: "mIsShowing=false" in d.sh("dumpsys window policy"), "the lock screen gone")
    finally:
        d.sh(f"locksettings clear --old {PIN}")
        until(d.unlocked, "the device unlocked again", timeout=10, every=0.5)


@rows("sendSms --phoneNumber 5551234 --message hello", "sms")
def sms(d):
    text = f"hello {time.time_ns()}"
    d.simee("sms", **{"from": "5551234", "text": text})
    until(lambda: f"address=5551234, body={text}" in d.sh("content query --uri content://sms/inbox --projection address:body"), "the message in the inbox")


def call_state(d):
    dump = d.sh("dumpsys telephony.registry")
    return re.search(r"mCallState=(\d)", dump).group(1), re.search(r"mCallIncomingNumber=(\S*)", dump).group(1)


@rows("phoneCall --action call --phoneNumber 5551234", "phone_call")
def call(d):
    d.simee("phone_call", action="incoming", number="5551234")
    until(lambda: call_state(d) == ("1", "5551234"), "the phone ringing")


@rows("phoneCall --action cancel --phoneNumber 5551234", "phone_call")
def cancel(d):
    if call_state(d)[0] != "1":
        d.emu("gsm", "call", "5551234")
        until(lambda: call_state(d)[0] == "1", "the phone ringing")
    d.simee("phone_call", action="cancel", number="5551234")
    until(lambda: call_state(d)[0] == "0", "the phone idle")


@rows("statusBar --action get", "status_bar (`read`)")
def status_bar(d):
    if "read" not in d.simee.help["status_bar"]["params"]:
        raise NoMethod("`status_bar` has no read (#4751)")
    demo = "am broadcast -a com.android.systemui.demo -e command"
    require(d.simee("status_bar", read=True)["overridden"] is False, "an override is reported before there is one")
    d.sh(f"settings put global sysui_demo_allowed 1; {demo} enter; {demo} clock -e hhmm 0941")
    try:
        require(d.simee("status_bar", read=True)["overridden"] is True, "adb's demo mode isn't reported")
    finally:
        d.sh(f"{demo} exit")
    until(lambda: d.simee("status_bar", read=True)["overridden"] is False, "the override gone")


@rows("wakeAndUnlock", "wake_and_unlock")
def wake(d):
    d.sh("input keyevent SLEEP")
    until(lambda: "mWakefulness=Awake" not in d.sh("dumpsys power"), "the device asleep")
    d.simee("wake_and_unlock")
    require("mWakefulness=Awake" in d.sh("dumpsys power"), "read back: the device isn't awake")
    until(lambda: "mIsShowing=false" in d.sh("dumpsys window policy"), "no lock screen")


@rows('setDeviceState --location {"mode":"static","latitude":37.422,"longitude":-122.084}', "location")
def location(d):
    # A place no earlier run left, near the harness's. The guest asks the GPS only while an app does: Maps.
    lat = round(37.422 + (time.time_ns() // 1000 % 900) / 100_000, 5)
    d.simee("location", latitude=lat, longitude=-122.084)
    maps = "com.google.android.apps.maps"
    grant = "; ".join(f"pm grant {maps} android.permission.ACCESS_{k}_LOCATION" for k in ("FINE", "COARSE"))
    d.sh(f"{grant}; am start -W -a android.intent.action.VIEW -d geo:0,0 {maps}")
    want = re.compile(rf"last location=Location\[gps {lat:.6f},-122\.084000")
    until(lambda: want.search(d.sh("dumpsys location")), "the place in the guest's GPS provider", timeout=15)
    d.sh(f"am force-stop {maps}")


@rows('setDeviceState --networkCondition {"profile":"3g"}', "network_shape")
def network(d):
    fast = d.fetch_ms()
    d.simee("network_shape", preset="3g")
    slow = d.fetch_ms()
    require(slow > fast + 200, f"read back: 60 kB took the guest {slow:.0f} ms, {fast:.0f} ms before")


@rows('setDeviceState --networkCondition {"reset":true}', "network_clear")
def network_reset(d):
    d.emu("network", "speed", "gsm")
    slow = d.fetch_ms(6_000)
    d.simee("network_clear")
    fast = d.fetch_ms(6_000)
    require(slow > fast + 200, f"read back: 6 kB took the guest {fast:.0f} ms after the reset, {slow:.0f} ms before")


def theme(d, mode, night):
    d.sh(f"cmd uimode night {'no' if night == 'yes' else 'yes'}")
    d.simee("appearance", mode=mode)
    require(f"Night mode: {night}" in d.sh("cmd uimode night"), f"read back: {d.sh('cmd uimode night').strip()}")


@rows("displayConfig --theme dark", "appearance")
def dark(d):
    theme(d, "dark", "yes")


@rows("displayConfig --theme light", "appearance")
def light_theme(d):
    theme(d, "light", "no")


@rows("getLogs --since sessionStart --minPriority E", "logs")
def logs(d):
    since = int(d.sh("date +%s%3N"))
    said = f"simee-direct {time.time_ns()}"
    d.sh(f"log -p e -t SimeeDirect '{said}'; log -p i -t SimeeDirect 'info {said}'")
    lines = d.simee("logs", since=since, min_level="error")["lines"]
    require(any(line.endswith(said) and " E SimeeDirect" in line for line in lines), f"the line adb just logged isn't in the {len(lines)} answered")
    require(not any(f"info {said}" in line for line in lines), "a line below the asked level was answered")


def shade(d):
    return "NotificationShade" in re.search(r"mCurrentFocus=.*", d.sh("dumpsys window")).group()


@rows("systemTray --action open", "global_action (`notifications`)")
def tray_open(d):
    d.sh("cmd statusbar collapse")
    until(lambda: not shade(d), "the shade closed")
    d.simee("global_action", action="notifications")
    until(lambda: shade(d), "the shade in front")


@rows("systemTray --action close", "global_action (`back`)")
def tray_close(d):
    d.sh("cmd statusbar expand-notifications")
    until(lambda: shade(d), "the shade in front")
    d.simee("global_action", action="back")
    until(lambda: not shade(d), "the shade closed")


@rows("openLink --url https://example.com", "open_url")
def open_link(d):
    d.sh(f"am force-stop {BROWSER}; input keyevent HOME")
    # The script's own page, not example.com: its server says whether the browser asked for it.
    path = d.page.fresh()
    d.simee("open_url", url=d.link(path))
    until(lambda: d.page.visited(path) and BROWSER in d.top(), "the link loaded by the browser in front", timeout=10)


@rows("multiTouch --action tap --x 540 --y 1200", "multi_touch")
def multi_touch(d):
    d.sh("input keyevent HOME")
    d.simee("multi_touch", action="tap", x=360, y=700)
    two = [p for a, p in d.motions() if len(p) == 2]
    require(two, "read back: the guest took no event with two fingers")
    mid = [sum(p[i] for p in two[0]) / 2 for i in (0, 1)]
    require(abs(mid[0] - 360) < 3 and abs(mid[1] - 700) < 3, f"read back: the fingers were about {mid}, not (360, 700)")


@rows("pinchOn --direction in", "pinch")
def pinch(d):
    d.settings_page()
    d.simee("pinch", direction="in")
    apart = [abs(p[0][0] - p[1][0]) + abs(p[0][1] - p[1][1]) for a, p in d.motions() if len(p) == 2]
    require(len(apart) > 2 and all(a >= b for a, b in zip(apart, apart[1:])) and apart[0] > apart[-1] + 20, f"read back: the fingers were {apart} px apart")


@rows("videoRecording --action start", "record_start")
def record_start(d):
    d.settings_page()
    started = d.simee("record_start")
    d.recording_id, d.recording = started["id"], recording_dir(started)
    d.sh("input swipe 360 1000 360 400 800; input swipe 360 400 360 1000 800")
    until(lambda: recording_segments(d.recording), "a video segment on disk", timeout=8)


@rows("videoRecording --action stop", "record_stop, recording_export")
def record_stop(d):
    require(d.recording, "no recording was started")
    d.simee("record_stop", id=d.recording_id)
    recording_plays(d)
    stopped = len(recording_segments(d.recording))
    d.sh("input swipe 360 1000 360 400 300")
    require(len(recording_segments(d.recording)) == stopped, "read back: it still records")


@rows("captureAudio --seconds 1", "audio_capture_start, audio_capture_stop")
def audio(d):
    wav = os.path.join(d.tmp, f"audio-{time.time_ns()}.wav")
    d.sh("cmd media_session volume --stream 2 --set 7", check=False)
    started = d.simee("audio_capture_start", path=wav)
    try:
        d.emu("gsm", "call", "5550000")
        # The capture has only what the phone plays, and a busy phone takes seconds to start ringing.
        until(lambda: "mCallState=1" in d.sh("dumpsys telephony.registry"), "the phone ringing", timeout=8)
        time.sleep(2.5)
    finally:
        d.simee("audio_capture_stop", _device=False, capture_id=started["capture_id"])
        d.emu("gsm", "cancel", "5550000")
    seconds, peak, _ = drain_pcm(wav)
    require(seconds > 0.5 and peak > 0.01, f"read back: the WAV has {seconds:.1f} s with a peak of {peak:.3f} while the phone rang")


@rows('injectAudioInput --tone {"frequencyHz":440,"durationMs":500}', "mic_source")
def inject(d):
    d.simee("mic_source", source="tone", hz=440, duration_ms=500)
    try:
        # The sound card's capture, read by the guest's own tinyalsa.
        # API 30's card takes stereo alone, newer ones one channel.
        capture = "su 0 tinycap /data/local/tmp/mic.wav -D 0 -d 0 -c {} -r 48000 -b 16 -T 2"
        if "Captured 0 frames" in d.sh(capture.format(1) + " 2>&1", check=False):
            d.simee("mic_source", source="tone", hz=440, duration_ms=500)
            d.sh(capture.format(2))
        d.sh("su 0 chmod 644 /data/local/tmp/mic.wav")
        wav = os.path.join(d.tmp, f"mic-{time.time_ns()}.wav")
        run_tool([d.adb, "-s", d.serial, "pull", "/data/local/tmp/mic.wav", wav])
    finally:
        d.simee("mic_source", source="off")
        d.sh("rm -f /data/local/tmp/mic.wav", check=False)
    with open(wav, "rb") as f:
        head = f.read(44)
        channels = int.from_bytes(head[22:24], "little")
        pcm = array.array("h", f.read())[::channels]
    crossings = sum(1 for a, b in zip(pcm, pcm[1:]) if a < 0 <= b)
    loud = sum(1 for v in pcm if abs(v) > 300) / 48000
    require(210 <= crossings <= 230 and 0.4 < loud < 0.55, f"read back: {crossings} cycles in {loud:.2f} s of sound, not 220 in 0.5 s")


@rows("deviceSnapshot --action capture --snapshotName simee-harness", "device_snapshot")
def snapshot(d):
    note = f"/data/data/{SETTINGS}/files/simee-direct"
    owned = f"mkdir -p {os.path.dirname(note)}; echo %s > {note}; chown -R $(stat -c %%u:%%g /data/data/{SETTINGS}) {os.path.dirname(note)}"
    night = lambda: d.sh("cmd uimode night").strip()  # noqa: E731
    try:
        d.sh(f"cmd uimode night no; su 0 sh -c '{owned % 'before'}'")
        with contextlib.suppress(Fail):  # one an interrupted run left
            d.simee("device_snapshot", action="delete", name="simee-harness")
        d.simee("device_snapshot", action="capture", name="simee-harness", apps=[SETTINGS])
        d.sh(f"cmd uimode night yes; su 0 sh -c '{owned % 'after'}'")
        d.simee("device_snapshot", action="restore", name="simee-harness")
        d.simee("device_snapshot", action="delete", name="simee-harness")
        kept = d.sh(f"su 0 cat {note}").strip()
        require((kept, night()) == ("before", "Night mode: no"), f"read back: the app's file says {kept}, {night()}")
    finally:
        d.sh(f"cmd uimode night no; su 0 rm -f {note}", check=False)
