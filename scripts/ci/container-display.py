#!/usr/bin/env python3
"""Checks a container device's display.sock (#210): that a client gets frames of the screen as `screencap` sees it, that a
swipe moves what is on it, and that HOME leaves the app. Usage: container-display.py SERIAL SOCKET, with Settings in front.
The protocol is crates/sim-core/src/stream.rs."""

import socket
import struct
import subprocess
import sys
import threading
import time

serial, path = sys.argv[1:]


def adb(*args):
    return subprocess.run(["adb", "-s", serial, *args], capture_output=True, timeout=60, check=True).stdout


class Client:
    def __init__(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(path)
        self.frame, self.count = None, 0
        self.lock = threading.Condition()
        threading.Thread(target=self.read, daemon=True).start()
        self.send("hello 4096")

    def send(self, line):
        self.sock.sendall(line.encode() + b"\n")

    def read(self):
        f = self.sock.makefile("rb")
        while len(head := f.read(32)) == 32:
            magic, w, h, _, _, _, size = struct.unpack("<4sIIIIQI", head)
            assert magic == b"EMUF", magic
            rows = f.read(size)
            with self.lock:
                self.frame, self.count = (w, h, rows), self.count + 1
                self.lock.notify_all()

    def wait(self, what, ready, seconds=20):
        with self.lock:
            if not self.lock.wait_for(ready, seconds):
                sys.exit(f"::error::display.sock: {what} within {seconds} s ({self.count} frames so far)")


def differ(a, b):
    """How many of a sample of the pixels are more than a little apart."""
    at = range(0, len(a) - 4, 4 * 101)
    return sum(any(abs(a[i + k] - b[i + k]) > 8 for k in range(3)) for i in at) / len(at)


client = Client()
client.wait("no frame", lambda: client.frame)
apart = 1.0
for _ in range(10):  # the clock or a scroll bar may change between the two
    cap = adb("exec-out", "screencap")
    w, h, rows = client.frame
    if len(cap) >= len(rows):
        apart = differ(rows, cap[len(cap) - len(rows):])
    if apart < 0.02:
        break
    time.sleep(1)
print(f"display: {w}x{h}, {apart:.1%} of the pixels differ from screencap")
if apart >= 0.02 or len({rows[i:i + 3] for i in range(0, len(rows), 404)}) < 8:
    sys.exit("::error::display.sock's frame isn't the screen")

before, seen = client.frame[2], client.count
client.send(f"touch {w // 2} {h * 3 // 4} down")
for y in range(h * 3 // 4, h // 4, -h // 40):
    client.send(f"touch {w // 2} {y} move")
    time.sleep(0.016)
client.send(f"touch {w // 2} {h // 4} up")
client.wait("a swipe moved nothing", lambda: client.count > seen + 2 and differ(before, client.frame[2]) > 0.02)
print(f"swipe: {client.count - seen} frames")

client.send("key HOME")
for _ in range(20):
    front = next((x for x in adb("shell", "dumpsys", "activity", "activities").decode().splitlines() if "ResumedActivity" in x), "")
    if "auncher" in front:
        break
    time.sleep(0.5)
else:
    sys.exit(f"::error::HOME didn't leave Settings: {front}")
print("DISPLAY AND INPUT WORK")
