#!/usr/bin/env python3
"""The host's end of one network transfer with a guest (scripts/bench/linux-kvm.sh --io).

  net-server.py to|from MIB PORT_FILE

Listens on the host's loopback (a guest reaches it at 10.0.2.2), writes its port to PORT_FILE, and takes one
connection: `to` sends MIB MiB to the guest and waits for it to close, `from` reads MIB MiB from it. Prints
the seconds from the first byte to the last; exits 1 when not all of it arrived or nobody connected in 30 s.
"""
import os
import socket
import sys
import time

MIB = 1 << 20


def main(way, mib, port_file):
    server = socket.create_server(('127.0.0.1', 0))
    server.settimeout(30)
    # Renamed into place, so a reader never sees half a number.
    with open(port_file + '.tmp', 'w') as f:
        f.write(str(server.getsockname()[1]))
    os.replace(port_file + '.tmp', port_file)
    conn, _ = server.accept()
    if way == 'to':
        chunk = os.urandom(MIB)
        start = time.monotonic()
        for _ in range(mib):
            conn.sendall(chunk)
        conn.shutdown(socket.SHUT_WR)
        while conn.recv(1 << 16):
            pass
        got = mib * MIB
    else:
        got, start = 0, None
        while data := conn.recv(MIB):
            start = start or time.monotonic()
            got += len(data)
    if got != mib * MIB:
        print(f'net-server.py: {got} of {mib * MIB} bytes arrived', file=sys.stderr)
        return 1
    print(f'{time.monotonic() - start:.4f}')
    return 0


if __name__ == '__main__':
    if len(sys.argv) != 4 or sys.argv[1] not in ('to', 'from'):
        sys.exit(__doc__)
    sys.exit(main(sys.argv[1], int(sys.argv[2]), sys.argv[3]))
