#!/usr/bin/env python3
"""A stand-in for a running emu, so a `simee screenshot` can be forwarded and timed with no guest.

    python3 -I scripts/bench/fake-emu-console.py <avd-home> <running-dir> <avd>

Advertises this process as `<avd>`'s emu in <running-dir> (`pid_<pid>.ini`, `emulator=simee`, as
emu writes it), listens on a console port that answers `screenshot <path>` with a 2x1 PNG written
to <path> at once and every other command with `OK`, and opens `<avd-home>/<avd>.avd/simee/
display.sock`. It prints `ready` once all three are up and runs until it is stopped; it removes
its advertisement and socket then. scripts/bench/cli-start.sh uses it: what it times is the
`simee` process, not a device.
"""
import os
import signal
import socket
import struct
import sys
import threading
import zlib


def png_2x1():
    def chunk(kind, data):
        return struct.pack('>I', len(data)) + kind + data + struct.pack('>I', zlib.crc32(kind + data))

    raw = b'\x00' + bytes([9, 9, 9, 8, 8, 8])
    return (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>IIBBBBB', 2, 1, 8, 2, 0, 0, 0)) +
            chunk(b'IDAT', zlib.compress(raw)) + chunk(b'IEND', b''))


PNG = png_2x1()


def console(conn):
    with conn, conn.makefile('rb') as lines:
        conn.sendall(b"Android Console: type 'help' for a list of commands\r\nOK\r\n")
        for line in lines:
            words = line.decode('utf-8', 'replace').split()
            if words == ['quit']:
                return
            if len(words) == 2 and words[0] == 'screenshot':
                with open(words[1], 'wb') as f:
                    f.write(PNG)
                reply = f'{words[1]} (2x1, frame 3)\r\nOK'
            else:
                reply = 'OK'
            conn.sendall(reply.encode() + b'\r\n')


def drain(conn):
    with conn:
        while conn.recv(1 << 16):
            pass


def serve(listener, handle):
    while True:
        conn, _ = listener.accept()
        threading.Thread(target=handle, args=(conn,), daemon=True).start()


def main():
    avd_home, running, avd = sys.argv[1:4]
    tcp = socket.create_server(('127.0.0.1', 0))
    port = tcp.getsockname()[1]
    state = os.path.join(avd_home, f'{avd}.avd', 'simee')
    os.makedirs(state, exist_ok=True)
    display_path = os.path.join(state, 'display.sock')
    if os.path.exists(display_path):
        os.remove(display_path)
    display = socket.socket(socket.AF_UNIX)
    display.bind(display_path)
    display.listen()
    os.makedirs(running, exist_ok=True)
    ad = os.path.join(running, f'pid_{os.getpid()}.ini')
    with open(ad, 'w') as f:
        f.write(f'port.serial={port}\nport.adb={port + 1}\navd.name={avd}\nemulator=simee\n')

    def stop(*_):
        for path in (ad, display_path):
            if os.path.exists(path):
                os.remove(path)
        os._exit(0)

    signal.signal(signal.SIGINT, stop)
    signal.signal(signal.SIGTERM, stop)
    threading.Thread(target=serve, args=(tcp, console), daemon=True).start()
    threading.Thread(target=serve, args=(display, drain), daemon=True).start()
    print('ready', flush=True)
    signal.pause()


if __name__ == '__main__':
    main()
