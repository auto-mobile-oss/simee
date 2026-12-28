#!/usr/bin/env python3
"""Writes the program scripts/bench/qemu-arms.sh gives emu as EMU_QEMU for one arm: it runs the arm's
QEMU with emu's own command line, edited, and a monitor socket.

    qemu_wrap.py <out> <monitor socket> <qemu>[;model=NAME][;cpu=FLAGS][;append=WORDS][;drop=WORDS][;accel=OPTS][;arg=ARG]...

  model=NAME    in place of -cpu's model, whose flags stay (`Nehalem`)
  cpu=FLAGS     added to emu's -cpu (`+invtsc,vendor=GenuineIntel`)
  append=WORDS  added to the guest kernel's command line, space separated; drop=WORDS removes words
  accel=OPTS    added to -accel (`tb-size=2048`)
  arg=ARG       one more argument, as it is (`arg=-perfmap`)
"""
import json
import os
import sys

TEMPLATE = """#!/usr/bin/env python3
import os, sys
QEMU, MONITOR, EDITS = %s
args = sys.argv[1:]
if "-kernel" in args:
    for key, value in EDITS:
        if key == "arg":
            args.append(value)
        elif key == "model":
            i = args.index("-cpu") + 1
            args[i] = ",".join([value] + args[i].split(",")[1:])
        elif key in ("cpu", "accel"):
            args[args.index("-" + key) + 1] += "," + value
        else:
            i = args.index("-append") + 1
            words = args[i].split(" ")
            words = words + value.split(" ") if key == "append" else [w for w in words if w not in value.split(" ")]
            args[i] = " ".join(words)
    args += ["-monitor", "unix:" + MONITOR + ",server=on,wait=off"]
os.execv(QEMU, [QEMU] + args)
"""


def parse(spec):
    qemu, *edits = spec.split(";")
    out = []
    for e in edits:
        key, eq, value = e.partition("=")
        if key not in ("model", "cpu", "append", "drop", "accel", "arg") or not eq or not value:
            raise ValueError(f"{e!r}: expected model=, cpu=, append=, drop=, accel= or arg=")
        out.append([key, value])
    return qemu, out


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    out, monitor, spec = sys.argv[1:]
    try:
        qemu, edits = parse(spec)
    except ValueError as e:
        sys.exit(f"qemu_wrap.py: {e}")
    qemu = os.path.abspath(qemu)
    if not os.access(qemu, os.X_OK):
        sys.exit(f"qemu_wrap.py: no program at {qemu}")
    with open(out, "w") as f:
        f.write(TEMPLATE % json.dumps([qemu, monitor, edits]))
    os.chmod(out, 0o755)


if __name__ == "__main__":
    main()
