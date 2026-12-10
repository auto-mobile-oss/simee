#!/usr/bin/env python3
"""The reference arms of ui-observe.sh (#2122): AutoMobile's CtrlProxy and `uiautomator dump`, on the
screen ui-observe-call.py left (the Contacts app's new-contact form, a text field focused); prints
key=value lines.

    ui-observe-ref.py ctrlproxy SOCKET DEVICE ADB SERIAL OBSERVES INPUTS IDLE
    ui-observe-ref.py uiautomator ADB SERIAL DUMPS

ctrlproxy  CtrlProxy (dev.jasonpearson.automobile.ctrlproxy, installed by ui-observe.sh) is enabled as
           an accessibility service for this call only and its WebSocket (device tcp:8765, `adb
           forward`ed to a
           free host port) driven the way AutoMobile drives it. simee's reader is stopped
           first, so one tree reader runs at a time. On the host's monotonic clock:
  cold     from enabling the service to the first `request_hierarchy` reply (the service's start, its
           server's start and the first extraction)
  warm     OBSERVES `request_hierarchy` calls one after another: the host's wall time from sending
           to the reply (p50, p95), CtrlProxy's own extraction time (its perfTiming
           `extractHierarchy`, the extractionTimeMs it logs) p50, the reply's bytes, nodes
  watch    INPUTS `type` calls of one letter through simee serve's SOCKET (the same input path as
           the simee arm), 1.5 s apart: from sending `type` to the first unsolicited
           `hierarchy_update` push after it (p50, p95), its bytes, inputs with no push
  idle     IDLE seconds with no input after the watch phase: `hierarchy_update` pushes per minute
  The service setting is restored and the forward removed on the way out, whatever happened.
uiautomator  the stock reference: simee's reader is stopped (it holds the one UiAutomation
           connection), then DUMPS `adb exec-out uiautomator dump /dev/tty`: the host's wall time to
           a parsed XML tree (p50, p95), its bytes, nodes. It reads the focused window only.
Exits 1 with the reason when the setup or a call fails.
"""
import base64
import json
import os
import re
import socket
import struct
import subprocess
import sys
import threading
import time
import xml.etree.ElementTree as ET

PKG = "dev.jasonpearson.automobile.ctrlproxy"
SERVICE = f"{PKG}/{PKG}.CtrlProxy"


def pct(values, q):
    v = sorted(values)
    return v[min(len(v) - 1, int(round(q * (len(v) - 1))))]


class Adb:
    def __init__(self, adb, serial):
        self.base = [adb, "-s", serial]

    def sh(self, *a):
        return subprocess.run([*self.base, "shell", *a], capture_output=True, text=True).stdout

    def run(self, *a):
        return subprocess.run([*self.base, *a], capture_output=True)

    def stop_simee_reader(self):
        m = re.match(r"\s*(\d+)", self.sh("cat", "/data/local/tmp/simee-ui.pid"))
        if m:
            self.sh("kill", m.group(1))
            time.sleep(1)


class Api:
    """simee serve's JSON-lines socket, for the input calls."""

    def __init__(self, path):
        self.s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.s.connect(path)
        self.f = self.s.makefile("rwb")
        self.n = 0

    def call(self, method, **params):
        self.n += 1
        self.f.write(json.dumps({"id": self.n, "method": method, "params": params}).encode() + b"\n")
        self.f.flush()
        reply = json.loads(self.f.readline())
        if not reply.get("ok"):
            sys.exit(f"{method}: {reply.get('error')}")
        return reply["result"]


class Ws:
    """A minimal RFC 6455 client (text frames, pings answered), enough for CtrlProxy's /ws."""

    def __init__(self, port, timeout=10):
        self.s = socket.create_connection(("127.0.0.1", port), timeout=timeout)
        key = base64.b64encode(os.urandom(16)).decode()
        self.s.sendall(
            (
                f"GET /ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n"
                f"Sec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
            ).encode()
        )
        self.buf = b""
        while b"\r\n\r\n" not in self.buf:
            c = self.s.recv(4096)
            if not c:
                raise EOFError("closed during the handshake")
            self.buf += c
        head, self.buf = self.buf.split(b"\r\n\r\n", 1)
        if b" 101 " not in head.split(b"\r\n", 1)[0]:
            raise ConnectionError(head.split(b"\r\n", 1)[0].decode(errors="replace"))
        self.lock = threading.Lock()

    def _n(self, n):
        while len(self.buf) < n:
            c = self.s.recv(1 << 16)
            if not c:
                raise EOFError("closed")
            self.buf += c
        d, self.buf = self.buf[:n], self.buf[n:]
        return d

    def _send(self, op, payload):
        mask = os.urandom(4)
        n = len(payload)
        if n < 126:
            head = struct.pack(">BB", 0x80 | op, 0x80 | n)
        elif n < 1 << 16:
            head = struct.pack(">BBH", 0x80 | op, 0x80 | 126, n)
        else:
            head = struct.pack(">BBQ", 0x80 | op, 0x80 | 127, n)
        body = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        with self.lock:
            self.s.sendall(head + mask + body)

    def send(self, obj):
        self._send(0x1, json.dumps(obj).encode())

    def recv(self):
        """The next text message, as (host monotonic time it completed, bytes, parsed JSON)."""
        msg, op = b"", None
        while True:
            b0, b1 = self._n(2)
            n = b1 & 0x7F
            if n == 126:
                n = struct.unpack(">H", self._n(2))[0]
            elif n == 127:
                n = struct.unpack(">Q", self._n(8))[0]
            mask = self._n(4) if b1 & 0x80 else None
            data = self._n(n)
            if mask:
                data = bytes(b ^ mask[i % 4] for i, b in enumerate(data))
            o = b0 & 0x0F
            if o == 0x9:
                self._send(0xA, data)
                continue
            if o == 0x8:
                raise EOFError("closed by CtrlProxy")
            if o == 0xA:
                continue
            if o != 0x0:
                op, msg = o, b""
            msg += data
            if b0 & 0x80 and op == 0x1:
                return time.monotonic(), len(msg), json.loads(msg)

    def close(self):
        try:
            self._send(0x8, b"")
        except OSError:
            pass
        self.s.close()


def tree_nodes(n):
    """Nodes with a class in CtrlProxy's tree (a node's children are `node`: one object or a list)."""
    if not isinstance(n, dict):
        return 0
    kids = n.get("node")
    kids = kids if isinstance(kids, list) else [kids] if kids else []
    return (1 if n.get("className") else 0) + sum(tree_nodes(k) for k in kids)


def extraction_ms(perf):
    for e in perf or []:
        if e.get("name") == "extractHierarchy":
            return e.get("durationMs")
        got = extraction_ms(e.get("children"))
        if got is not None:
            return got
    return None


def ctrlproxy(argv):
    sock, device, adb, serial, observes, inputs, idle = argv
    observes, inputs, idle = int(observes), int(inputs), int(idle)
    d = Adb(adb, serial)
    if PKG not in d.sh("pm", "list", "packages", PKG):
        sys.exit(f"ctrlproxy: {PKG} is not installed")
    d.stop_simee_reader()
    prior = d.sh("settings", "get", "secure", "enabled_accessibility_services").strip()
    d.sh("settings", "put", "secure", "enabled_accessibility_services", "''")
    d.sh("am", "force-stop", PKG)
    time.sleep(1)
    fwd = d.run("forward", "tcp:0", "tcp:8765")
    if fwd.returncode != 0 or not fwd.stdout.strip().isdigit():
        sys.exit(f"ctrlproxy: adb forward tcp:0 tcp:8765 failed: {fwd.stderr.decode(errors='replace').strip()}")
    hostport = int(fwd.stdout)
    ws = None
    try:
        # cold: enable, then connect as soon as the server answers, then one request_hierarchy.
        t = time.monotonic()
        d.sh("settings", "put", "secure", "enabled_accessibility_services", SERVICE)
        d.sh("settings", "put", "secure", "accessibility_enabled", "1")
        deadline = t + 30
        while ws is None:
            try:
                ws = Ws(hostport, timeout=5)
                _, _, hello = ws.recv()
                if hello.get("type") != "connected":
                    raise ConnectionError(f"greeting {hello.get('type')}")
            except (OSError, EOFError, ConnectionError, ValueError):
                ws = None
                if time.monotonic() > deadline:
                    sys.exit("ctrlproxy: its server didn't answer within 30 s of enabling the service")
                time.sleep(0.05)
        pending = {}  # requestId -> threading.Event, filled by the reader thread
        replies = {}
        pushes = []  # (monotonic, bytes) of each unsolicited hierarchy_update
        stop = threading.Event()

        def reader():
            while not stop.is_set():
                try:
                    at, size, m = ws.recv()
                except (OSError, EOFError, ValueError):
                    return
                rid = m.get("requestId")
                if rid in pending:
                    replies[rid] = (at, size, m)
                    pending.pop(rid).set()
                elif m.get("type") == "hierarchy_update" and not rid:
                    pushes.append((at, size))

        th = threading.Thread(target=reader, daemon=True)
        th.start()
        n = [0]

        def request():
            n[0] += 1
            rid = f"bench-{n[0]}"
            ev = threading.Event()
            pending[rid] = ev
            t0 = time.monotonic()
            ws.send({"type": "request_hierarchy", "requestId": rid})
            if not ev.wait(30):
                sys.exit("ctrlproxy: no reply to request_hierarchy in 30 s")
            at, size, m = replies.pop(rid)
            if m.get("type") != "hierarchy_update" or not isinstance(m.get("data"), dict):
                sys.exit(f"ctrlproxy: request_hierarchy answered {m.get('type')}: {str(m.get('error', ''))[:200]}")
            return t0, at, size, m

        _, at, _, _ = request()
        print(f"cp_cold_ms={(at - t) * 1000:.0f}")

        walls, extracts, sizes = [], [], []
        m = None
        for _ in range(observes):
            t0, at, size, m = request()
            walls.append((at - t0) * 1000)
            e = extraction_ms(m.get("perfTiming"))
            if e is not None:
                extracts.append(e)
            sizes.append(size)
        data = m["data"]
        print(f"cp_warm_p50_ms={pct(walls, .5):.1f} cp_warm_p95_ms={pct(walls, .95):.1f}")
        if extracts:
            print(f"cp_extract_p50_ms={pct(extracts, .5):.1f}")
        print(f"cp_bytes={pct(sizes, .5)} cp_windows={len(data.get('windows') or [])} cp_nodes={tree_nodes(data.get('hierarchy'))}")

        api = Api(sock)
        time.sleep(1)
        lat, psizes = [], []
        for _ in range(inputs):
            before = len(pushes)
            t0 = time.monotonic()
            api.call("type", device=device, text="a")
            time.sleep(1.5)
            new = [p for p in pushes[before:] if p[0] >= t0]
            if new:
                lat.append((new[0][0] - t0) * 1000)
                psizes.append(new[0][1])
        if lat:
            print(f"cp_watch_p50_ms={pct(lat, .5):.1f} cp_watch_p95_ms={pct(lat, .95):.1f} cp_push_bytes={pct(psizes, .5)}")
        print(f"cp_missed={inputs - len(lat)}")
        if idle > 0:
            time.sleep(2)
            before, t0 = len(pushes), time.monotonic()
            time.sleep(idle)
            print(f"cp_idle_per_min={(len(pushes) - before) * 60 / (time.monotonic() - t0):.1f}")
        stop.set()
    finally:
        if ws is not None:
            ws.close()
        if prior in ("", "null"):
            d.sh("settings", "delete", "secure", "enabled_accessibility_services")
        else:
            d.sh("settings", "put", "secure", "enabled_accessibility_services", f"'{prior}'")
        d.run("forward", "--remove", f"tcp:{hostport}")


def uiautomator(argv):
    adb, serial, dumps = argv
    d = Adb(adb, serial)
    d.stop_simee_reader()
    walls, sizes, nodes = [], [], 0
    for _ in range(int(dumps)):
        t0 = time.monotonic()
        out = d.run("exec-out", "uiautomator", "dump", "/dev/tty").stdout
        end = out.rfind(b"</hierarchy>")
        if end < 0:
            sys.exit(f"uiautomator: no hierarchy in its output: {out[-200:].decode(errors='replace')}")
        root = ET.fromstring(out[: end + len(b"</hierarchy>")])
        walls.append((time.monotonic() - t0) * 1000)
        sizes.append(end + len(b"</hierarchy>"))
        nodes = sum(1 for _ in root.iter("node"))
    print(f"ua_p50_ms={pct(walls, .5):.1f} ua_p95_ms={pct(walls, .95):.1f} ua_bytes={pct(sizes, .5)} ua_nodes={nodes}")


def main(argv):
    if argv[:1] == ["ctrlproxy"] and len(argv) == 8:
        ctrlproxy(argv[1:])
    elif argv[:1] == ["uiautomator"] and len(argv) == 4:
        uiautomator(argv[1:])
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main(sys.argv[1:])
