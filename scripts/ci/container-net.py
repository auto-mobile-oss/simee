#!/usr/bin/env python3
"""The network of a device in a container, for container-boot.sh: container-net.py SERIAL.

The guest reaches the host at 10.0.2.2 and names through 10.0.2.3; the console's `network delay`, `gsm data` and `redir`
do what they do on a virtual machine, and adb goes on while the guest is offline. Prints what a transfer carries (a
shared runner's numbers). With EMU_NET=pasta it only prints those: pasta has no console and no way to 10.0.2.2.
"""
import os
import socket
import subprocess
import sys
import threading
import time

serial = sys.argv[1]
MIB = 1 << 20
SIZE = 200 * MIB


def adb(*args, seconds=60):
    run = subprocess.run(["adb", "-s", serial, *args], capture_output=True, text=True, timeout=seconds)
    return (run.stdout + run.stderr).replace("\r", "").strip()


def console(*words):
    answer = adb("emu", *words)
    if answer.splitlines()[-1:] != ["OK"]:
        sys.exit(f"::error::emu {' '.join(words)}: {answer}")
    return answer


def serve(server, rates):
    """Answers `down` with SIZE bytes, `up` by reading them and anything else with one word."""
    while True:
        client, _ = server.accept()
        with client:
            word = client.makefile("rb").readline().strip()
            start = time.monotonic()
            if word == b"down":
                client.sendall(bytes(SIZE))
                client.shutdown(socket.SHUT_WR)
                while client.recv(MIB):  # until the guest has it all and hangs up
                    pass
                rates.append(SIZE / MIB / (time.monotonic() - start))
            elif word == b"up":
                got = 0
                while part := client.recv(MIB):
                    got += len(part)
                rates.append(got / MIB / (time.monotonic() - start))
            else:
                client.sendall(b"hello\n")


server = socket.create_server(("0.0.0.0", 0))
port = server.getsockname()[1]
rates = []
threading.Thread(target=serve, args=(server, rates), daemon=True).start()


def hello(host="10.0.2.2"):
    """How long the guest takes to connect, ask and be answered; none without an answer."""
    start = time.monotonic()
    said = adb("shell", f"echo hi | timeout 5 nc {host} {port}")
    return time.monotonic() - start if said == "hello" else None


# The host's own address, which both kinds of network reach.
with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as route:
    route.connect(("192.0.2.1", 9))
    host = route.getsockname()[0]

if os.environ.get("EMU_NET") != "pasta":
    plain = min(filter(None, (hello() for _ in range(5))), default=None)
    if plain is None:
        sys.exit("::error::the guest doesn't reach the host at 10.0.2.2")
    console("network", "delay", "400")
    slow = hello()
    console("network", "delay", "none")
    print(f"an answer from the host: {plain * 1000:.0f} ms, {(slow or 0) * 1000:.0f} ms with a delay of 400 ms")
    if slow is None or slow < plain + 0.4:
        sys.exit("::error::network delay changes nothing")
    console("gsm", "data", "off")
    offline = hello()
    console("gsm", "data", "on")
    if offline is not None:
        sys.exit("::error::the guest is online after gsm data off")
    if hello() is None:
        sys.exit("::error::the guest is still offline after gsm data on")

    # Android's own check that the network reaches the internet, names included.
    for _ in range(60):
        if "VALIDATED" in adb("shell", "dumpsys connectivity | grep -E 'NetworkAgentInfo.*ETHERNET'"):
            break
        time.sleep(1)
    else:
        print(adb("shell", "dumpsys connectivity | grep NetworkAgentInfo"), console("network", "dns"), sep="\n")
        sys.exit("::error::Android doesn't find its network connected to the internet")

    with socket.create_server(("127.0.0.1", 0)) as free:
        forward = free.getsockname()[1]
    console("redir", "add", f"tcp:{forward}:7000")
    guest = subprocess.Popen(["adb", "-s", serial, "shell", "echo from the guest | timeout 20 nc -l -p 7000"])
    said = b""
    for _ in range(40):
        try:
            with socket.create_connection(("127.0.0.1", forward), timeout=5) as client:
                said = client.recv(100)
        except OSError:
            pass
        if said:
            break
        time.sleep(0.25)
    guest.wait(30)
    console("redir", "del", f"tcp:{forward}")
    if said.strip() != b"from the guest":
        sys.exit(f"::error::nothing through the redirected port: {said!r}")

for _ in range(3):
    got = adb("shell", f"echo down | nc {host} {port} | wc -c", seconds=180)
    if got != str(SIZE):
        sys.exit(f"::error::a download of {SIZE} bytes brought {got}")
    adb("shell", f"(echo up; dd if=/dev/zero bs=1048576 count={SIZE // MIB} 2>/dev/null) | nc {host} {port}", seconds=180)
    print(f"to the guest {rates[-2]:.0f} MiB/s, from the guest {rates[-1]:.0f} MiB/s")
print("the network works")
