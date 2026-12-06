#!/usr/bin/env python3
"""One round of `observe` and `watch` timings against a running `simee serve`; prints key=value lines.

    ui-observe-call.py SOCKET DEVICE ADB SERIAL OBSERVES TAPS [IDLE]

The device shows the Contacts app's new-contact form with a text field focused; the round measures,
on the host's monotonic clock:
  cold   the first `observe` after the reader's process was killed in the guest (the dex stays
         pushed): the call's wall time, the reader's start included.
  warm   OBSERVES `observe` calls one after another: wall time p50 and p95, the reader's own
         read_ms p50, the reply's bytes (p50), the windows and nodes it holds.
  watch  TAPS inputs, a `type` of one letter into the focused field 1.5 s apart (each changes the
         field's text), with a `watch` long poll running on a second connection: per input, the time
         from sending `type` to the first diff frame that arrives after it (p50 and p95), and the
         diff's bytes (p50).
  cpu    the reader's CPU, % of a core, over the watch phase (guest /proc/<pid>/stat).
  idle   IDLE seconds (default 0: skipped) with no input after the watch phase, the long poll still
         running: diff frames per minute (the target is 0).
Used by ui-observe.sh. Exits 1 with the reason when the setup or a call fails.
"""
import json
import re
import socket
import subprocess
import sys
import threading
import time


def pct(values, q):
    v = sorted(values)
    return v[min(len(v) - 1, int(round(q * (len(v) - 1))))]


class Api:
    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.connect(path)
        self.f = self.s.makefile("rwb")
        self.n = 0

    def call(self, method, **params):
        self.n += 1
        self.f.write(json.dumps({"id": self.n, "method": method, "params": params}).encode() + b"\n")
        self.f.flush()
        line = self.f.readline()
        reply = json.loads(line)
        if not reply.get("ok"):
            sys.exit(f"{method}: {reply.get('error')}")
        return reply["result"], len(line)


def walk(n):
    yield n
    for c in n.get("children", []):
        yield from walk(c)


def main(argv):
    if len(argv) not in (6, 7):
        sys.exit(__doc__)
    sock, device, adb, serial, observes, taps = argv[:6]
    observes, taps = int(observes), int(taps)
    idle = int(argv[6]) if len(argv) == 7 else 0

    def sh(*a):
        return subprocess.run([adb, "-s", serial, "shell", *a], capture_output=True, text=True).stdout

    api = Api(sock)
    sh("input", "keyevent", "KEYCODE_HOME")
    sh("pm", "clear", "com.google.android.contacts")
    sh("pm", "clear", "com.android.contacts")
    sh("am", "start", "-a", "android.intent.action.INSERT", "-t", "vnd.android.cursor.dir/contact")
    fields = []
    for _ in range(10):
        time.sleep(1.5)
        try:
            frame, _ = api.call("observe", device=device)
        except SystemExit:
            continue
        fields = [
            (n["bounds"]["x"] + n["bounds"]["width"] // 2, n["bounds"]["y"] + n["bounds"]["height"] // 2)
            for w in frame["windows"]
            if w["kind"] == "app"
            for n in walk(w["root"])
            if n["native"].get("class", "").endswith("EditText") and "visible_to_user" in n["native"].get("flags", [])
        ]
        if fields:
            break
    if not fields:
        sys.exit("setup: no text field on screen")
    api.call("tap", device=device, x=fields[0][0], y=fields[0][1])
    time.sleep(1)

    def reader_pid():
        m = re.match(r"\s*(\d+)", sh("cat", "/data/local/tmp/simee-ui.pid"))
        return m.group(1) if m else None

    # cold: kill the reader, then one observe.
    pid = reader_pid()
    if pid:
        sh("kill", pid)
        time.sleep(1)
    t = time.monotonic()
    frame, size = api.call("observe", device=device)
    print(f"cold_ms={(time.monotonic() - t) * 1000:.0f}")
    pid = reader_pid()

    # warm
    walls, reads, sizes = [], [], []
    for _ in range(observes):
        t = time.monotonic()
        frame, size = api.call("observe", device=device)
        walls.append((time.monotonic() - t) * 1000)
        reads.append(frame["read_ms"])
        sizes.append(size)
    nodes = sum(1 for w in frame["windows"] for _ in walk(w["root"]))
    print(f"warm_p50_ms={pct(walls, .5):.1f} warm_p95_ms={pct(walls, .95):.1f} read_p50_ms={pct(reads, .5):.1f}")
    print(f"observe_bytes={pct(sizes, .5)} windows={len(frame['windows'])} nodes={nodes}")

    # watch: a long poll on its own connection.
    arrivals = []  # (monotonic, bytes) of each diff frame
    stop = threading.Event()

    def poll():
        w = Api(sock)
        res, _ = w.call("watch", device=device)
        cursor = res["cursor"]
        while not stop.is_set():
            f = w.f
            w.n += 1
            f.write(json.dumps({"id": w.n, "method": "watch", "params": {"device": device, "cursor": cursor, "wait_ms": 1000}}).encode() + b"\n")
            f.flush()
            line = f.readline()
            now = time.monotonic()
            r = json.loads(line)
            if not r.get("ok"):
                return
            r = r["result"]
            cursor = r.get("cursor", cursor)
            if r.get("frames"):
                arrivals.append((now, len(line)))
        w.call("watch", device=device, cursor=cursor, stop=True)

    def cpu_s(p):
        m = re.search(r"\) \S+ (?:\S+ ){10}(\d+) (\d+)", sh("cat", f"/proc/{p}/stat")) if p else None
        return (int(m.group(1)) + int(m.group(2))) / 100 if m else None

    th = threading.Thread(target=poll, daemon=True)
    th.start()
    time.sleep(2)
    c0, t0 = cpu_s(pid), time.monotonic()
    lat, dsizes = [], []
    for _ in range(taps):
        before = len(arrivals)
        t = time.monotonic()
        api.call("type", device=device, text="a")
        time.sleep(1.5)
        new = [a for a in arrivals[before:] if a[0] >= t]
        if new:
            lat.append((new[0][0] - t) * 1000)
            dsizes.append(new[0][1])
    c1, t1 = cpu_s(pid), time.monotonic()
    idle_per_min = None
    if idle > 0:
        time.sleep(2)
        before, ti = len(arrivals), time.monotonic()
        time.sleep(idle)
        idle_per_min = (len(arrivals) - before) * 60 / (time.monotonic() - ti)
    stop.set()
    th.join(timeout=5)
    if not lat:
        sys.exit("watch: no diff after any tap")
    print(f"watch_p50_ms={pct(lat, .5):.1f} watch_p95_ms={pct(lat, .95):.1f} diff_bytes={pct(dsizes, .5)} missed={taps - len(lat)}")
    if c0 is not None and c1 is not None:
        print(f"reader_cpu_pct={100 * (c1 - c0) / (t1 - t0):.2f}")
    if idle_per_min is not None:
        print(f"idle_per_min={idle_per_min:.1f}")


main(sys.argv[1:])
