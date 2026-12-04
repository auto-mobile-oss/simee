#!/usr/bin/env python3
"""One `ui_updates` call against a running `simee serve`, timed; prints one line of key=value.

    ui-updates-call.py SOCKET DEVICE APP SOURCE WINDOW_S [--keep-trace]

wall_ms is the call's own wall time on the host, so call_extra_ms (wall less the window) is what the
call adds: the app's answers to start and stop, reading the capture, writing the record. The rest is
the result's: duration_ms, passes, updates, skips, update_ms, frames (empty where null), and
trace_bytes (the size of the kept .ag-trace, iOS with --keep-trace). Used by ui-updates-ios.sh and
ui-updates-android.sh. Exits 1 with the API's error on a failed call.
"""
import json
import os
import socket
import sys
import time


def main(argv):
    keep = "--keep-trace" in argv
    args = [a for a in argv if a != "--keep-trace"]
    if len(args) != 5:
        sys.exit(__doc__)
    sock, device, app, source, window = args
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.connect(sock)
    f = s.makefile("rwb")
    params = {"device": device, "app": app, "source": source, "duration_s": float(window), "top": 5}
    if keep:
        params["keep_trace"] = True
    t0 = time.monotonic()
    f.write(json.dumps({"id": 1, "method": "ui_updates", "params": params}).encode() + b"\n")
    f.flush()
    reply = json.loads(f.readline())
    wall_ms = (time.monotonic() - t0) * 1000
    if not reply.get("ok"):
        sys.exit(f"ui_updates: {reply.get('error')}")
    r = reply["result"]
    out = {
        "wall_ms": f"{wall_ms:.0f}",
        "call_extra_ms": f"{wall_ms - float(window) * 1000:.0f}",
    }
    for key in ("duration_ms", "passes", "updates", "skips", "update_ms", "frames"):
        v = r.get(key)
        out[key] = "" if v is None else f"{v:g}" if isinstance(v, float) else str(v)
    tf = r.get("trace_file")
    out["trace_bytes"] = str(os.path.getsize(tf)) if tf and os.path.exists(tf) else ""
    print(" ".join(f"{k}={v}" for k, v in out.items()))


main(sys.argv[1:])
