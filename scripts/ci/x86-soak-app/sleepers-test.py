#!/usr/bin/env python3
"""Whether sleepers.c finds a sleeper that nobody woke, and only that one: sleepers-test.py <the built program>, on x86-64 Linux.

One thread sleeps on a futex whose word then changes without a wake; beside it threads sleep as they should.
"""

import ctypes
import os
import select
import subprocess
import sys
import threading
import time

FUTEX = 202
WAIT_BITSET_PRIVATE = 9 | 128
libc = ctypes.CDLL(None, use_errno=True)


def wait(word):
    # As bionic does it; ctypes gives up the interpreter's lock meanwhile.
    libc.syscall(ctypes.c_long(FUTEX), ctypes.byref(word), WAIT_BITSET_PRIVATE, ctypes.c_uint(1), None, None, ctypes.c_uint(0xFFFFFFFF))


lost, fine = ctypes.c_uint(1), ctypes.c_uint(1)
out, into = os.pipe()
epoll = select.epoll()
epoll.register(out, select.EPOLLIN)
poll = select.poll()
poll.register(out, select.POLLIN)
for target, args in ((wait, (lost,)), (wait, (fine,)), (epoll.poll, ()), (poll.poll, ()), (os.read, (out, 1)), (time.sleep, (60,))):
    threading.Thread(target=target, args=args, daemon=True).start()
time.sleep(1)
lost.value = 7
# sudo: as on the device, where it is root.
said = subprocess.run(["sudo", sys.argv[1], "1", str(os.getpid())], capture_output=True, text=True, timeout=30).stdout
print(said)
suspects = [line for line in said.splitlines() if line.startswith("SUSPECT")]
kinds = ("in futex", "in epoll_wait", "in poll", "in system call 0", "in clock_nanosleep")
missing = [kind for kind in kinds if kind not in said]
good = len(suspects) == 1 and f"{ctypes.addressof(lost):x}" in suspects[0] and not missing
print("ok" if good else f"FAILED: {len(suspects)} suspects where one is right, and none seen {missing}", flush=True)
# Its threads never end.
os._exit(0 if good else 1)
