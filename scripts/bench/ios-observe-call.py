#!/usr/bin/env python3
"""One arm of ios-observe.sh (#2122) on the screen the script left: `observe` through a running
`simee serve`, or AutoMobile's iOS CtrlProxy over its WebSocket; prints key=value lines.

    ios-observe-call.py simee SOCKET UDID OBSERVES
    ios-observe-call.py ctrlproxy PORT OBSERVES

simee      on the host's monotonic clock:
  cold     `observe_stop` (the device's accessibility helper exits), then one `observe`: the
           call's wall time, the helper's start included
  warm     OBSERVES `observe` calls one after another: wall time p50 and p95, the helper's own
           read_ms p50, the reply's bytes (p50), the windows and nodes the last frame holds
ctrlproxy  CtrlProxy, the XCTest runner AutoMobile started on the simulator (its WebSocket on the
           host's 127.0.0.1:PORT, the simulator sharing the host's network), driven the way
           AutoMobile drives it: OBSERVES `request_hierarchy` calls (a fresh capture each, never
           the `_if_stale` cache) one after another on one connection: the host's wall time from
           sending to the reply (p50, p95), CtrlProxy's own time (its perfTiming root's durationMs)
           p50, the reply's bytes (p50), the windows and nodes of the last reply. Unsolicited
           `hierarchy_update` pushes on the connection are skipped. Its cold start is the
           runner's (xcodebuild test-without-building), which ios-observe.sh times once.
Exits 1 with the reason when the setup or a call fails.
"""
import importlib.util
import json
import os
import socket
import sys
import time

# The minimal RFC 6455 client ui-observe-ref.py drives Android's CtrlProxy with (one copy), loaded
# without writing a bytecode cache into the checkout.
sys.dont_write_bytecode = True
_spec = importlib.util.spec_from_file_location("ui_observe_ref", os.path.join(os.path.dirname(os.path.abspath(__file__)), "ui-observe-ref.py"))
_ref = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(_ref)
Ws = _ref.Ws
pct = _ref.pct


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


def simee(argv):
    sock, udid, observes = argv
    observes = int(observes)
    api = Api(sock)
    api.call("observe_stop", device=udid)
    time.sleep(1)
    t = time.monotonic()
    frame, _ = api.call("observe", device=udid)
    print(f"cold_ms={(time.monotonic() - t) * 1000:.0f}")
    walls, reads, sizes = [], [], []
    for _ in range(observes):
        t = time.monotonic()
        frame, size = api.call("observe", device=udid)
        walls.append((time.monotonic() - t) * 1000)
        reads.append(frame["read_ms"])
        sizes.append(size)
    nodes = sum(1 for w in frame["windows"] for _ in walk(w["root"]))
    print(f"warm_p50_ms={pct(walls, .5):.1f} warm_p95_ms={pct(walls, .95):.1f} read_p50_ms={pct(reads, .5):.1f}")
    print(f"bytes={pct(sizes, .5)} windows={len(frame['windows'])} nodes={nodes}")


def cp_nodes(n):
    """Elements in CtrlProxy's iOS tree (a node's children are `node`: one object or a list)."""
    if not isinstance(n, dict):
        return 0
    kids = n.get("node")
    kids = kids if isinstance(kids, list) else [kids] if kids else []
    return 1 + sum(cp_nodes(k) for k in kids)


def ctrlproxy(argv):
    port, observes = int(argv[0]), int(argv[1])
    ws = Ws(port, timeout=30)
    walls, own, sizes = [], [], []
    m = None
    try:
        for i in range(observes):
            rid = f"bench-{os.getpid()}-{i}"
            t0 = time.monotonic()
            ws.send({"type": "request_hierarchy", "requestId": rid, "disableAllFiltering": False})
            while True:
                at, size, m = ws.recv()
                if m.get("requestId") == rid:
                    break
                if time.monotonic() - t0 > 30:
                    sys.exit("ctrlproxy: no reply to request_hierarchy in 30 s")
            if m.get("type") != "hierarchy_update" or not isinstance(m.get("data"), dict):
                sys.exit(f"ctrlproxy: request_hierarchy answered {m.get('type')}: {str(m.get('error', ''))[:200]}")
            walls.append((at - t0) * 1000)
            perf = m.get("perfTiming")
            if isinstance(perf, list):
                perf = perf[0] if perf else None
            if isinstance(perf, dict) and perf.get("durationMs") is not None:
                own.append(perf["durationMs"])
            sizes.append(size)
    finally:
        ws.close()
    data = m["data"]
    print(f"warm_p50_ms={pct(walls, .5):.1f} warm_p95_ms={pct(walls, .95):.1f}")
    if own:
        print(f"read_p50_ms={pct(own, .5):.1f}")
    print(f"bytes={pct(sizes, .5)} windows={len(data.get('windows') or [])} nodes={cp_nodes(data.get('hierarchy'))}")


def main(argv):
    if argv[:1] == ["simee"] and len(argv) == 4:
        simee(argv[1:])
    elif argv[:1] == ["ctrlproxy"] and len(argv) == 3:
        ctrlproxy(argv[1:])
    else:
        sys.exit(__doc__)


main(sys.argv[1:])
