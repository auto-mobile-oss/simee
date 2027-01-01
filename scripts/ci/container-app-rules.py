#!/usr/bin/env python3
"""Android's per-app firewall and data usage on a device in a container, for container-boot.sh:
container-app-rules.py SERIAL OUT.

Connects to a server on this host as one app's uid and as another's, turns the first app's networking off and on with
Android's own command, and compares what Android says each received with what the server sent.
"""
import re
import socket
import subprocess
import sys
import threading

serial, out = sys.argv[1:]
SIZE = 2 << 20


def shell(*args, seconds=60):
    run = subprocess.run(["adb", "-s", serial, "shell", *args], capture_output=True, text=True, timeout=seconds)
    return (run.stdout + run.stderr).replace("\r", "").strip()


def serve(server):
    while True:
        client, _ = server.accept()
        with client:
            try:
                client.sendall(bytes(SIZE))
            except OSError:
                pass


def fail(why):
    for name, command in [("usage", "dumpsys netstats"), ("connectivity", "dumpsys connectivity")]:
        with open(f"{out}/app-rules-{name}.txt", "w", encoding="utf-8") as f:
            f.write(shell(command))
    sys.exit(f"::error::app rules: {why}")


server = socket.create_server(("127.0.0.1", 0))
port = server.getsockname()[1]
threading.Thread(target=serve, args=(server,), daemon=True).start()


def fetch(uid):
    """How many bytes an app gets."""
    answer = shell(f"su {uid} toybox nc -w 4 10.0.2.2 {port} </dev/null 2>/dev/null | wc -c").split()
    return int(answer[-1]) if answer and answer[-1].isdigit() else fail(f"uid {uid}: {answer}")


def received(uid):
    """What Android's own usage map says an app received."""
    found = re.search(rf"mAppUidStatsMap:.*?^\s*{uid} (\d+) ", shell("dumpsys netstats"), re.S | re.M)
    return int(found.group(1)) if found else 0


def networking(package, on):
    answer = shell(f"cmd connectivity set-package-networking-enabled {'true' if on else 'false'} {package}")
    if "rror" in answer or "xception" in answer:
        fail(answer)


apps = dict(re.findall(r"^package:(\S+) uid:(1\d{4})$", shell("pm list packages -U"), re.M))
uids = {}
for package, uid in apps.items():
    uids.setdefault(uid, package)
if len(uids) < 2:
    fail(f"two apps are needed: {apps}")
(blocked, package), (other, _) = list(uids.items())[:2]

before = {uid: received(uid) for uid in (blocked, other)}
for uid in (blocked, other):
    if (got := fetch(uid)) != SIZE:
        fail(f"uid {uid} got {got} of {SIZE} bytes before any rule")
for uid in (blocked, other):
    counted = received(uid) - before[uid]
    if not SIZE <= counted <= SIZE * 1.2:
        fail(f"uid {uid} received {SIZE} bytes and Android counted {counted}")
    print(f"uid {uid} received {SIZE} bytes, Android counted {counted}")

if "rror" in (answer := shell("cmd connectivity set-chain3-enabled true")):
    fail(answer)
networking(package, False)
if got := fetch(blocked):
    fail(f"{package} got {got} bytes with its networking off")
if (got := fetch(other)) != SIZE:
    fail(f"uid {other} got {got} bytes while another app's networking was off")
networking(package, True)
if (got := fetch(blocked)) != SIZE:
    fail(f"{package} got {got} bytes with its networking on again")
shell("cmd connectivity set-chain3-enabled false")
print(f"Android's firewall stops {package} and nothing else")
