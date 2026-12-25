#!/usr/bin/env python3
"""scripts/qemu/tcg-coherence.c in a Linux guest on simee's own x86-64 CPU, for `.github/workflows/x86-smc-linux.yml`.

  pack <initramfs> <init> <tcg-coherence>
  run <x86_boot> <kernel> <initramfs> --seconds N [--tests a,b] <engine>:<vCPUs>...

An engine is kvm, soft, interpreter, or checkN: soft with EMU_X86_CHECK=N, the first N runs of each block interpreted
too and compared, by the `x86_boot-check` beside `x86_boot`. `run` prints a table and fails when a test
has a wrong answer, no rounds, or no result.
"""

import argparse
import os
import re
import subprocess
import sys
import time
from pathlib import Path

COUNT = ["remap", "smc", "alias", "protect", "cow", "huge", "switch"]
TESTS = [*COUNT, "tsc"]
CMDLINE = "8250.nr_uarts=1 console=ttyS0 earlycon=uart8250,io,0x3f8,115200 no_timer_check panic=-1 rdinit=/init"
# To the first program, with room.
BOOT = {"kvm": 60, "soft": 120, "interpreter": 400, "check": 400}
# A test looks at the clock between rounds only, and a round can be long on a slow CPU.
SLOWER = {"kvm": 3, "soft": 3, "interpreter": 6, "check": 6}
KERNEL_SAYS = re.compile(r"\bBUG\b|WARNING: CPU|Oops|soft lockup|hard LOCKUP|rcu.*stall|Kernel panic|segfault|general protection|clocksource:.*unstable")


def pack(out, init, program):
    """The `newc` format of cpio: a header of hexadecimal fields, the name, the content, both to 4 bytes."""
    entries = [(name, 0o040755, b"", (0, 0)) for name in ("dev", "proc", "sys")]
    entries.append(("dev/console", 0o020600, b"", (5, 1)))
    entries += [("init", 0o100755, Path(init).read_bytes(), (0, 0)), ("tcg-coherence", 0o100755, Path(program).read_bytes(), (0, 0))]
    entries.append(("TRAILER!!!", 0, b"", (0, 0)))
    made = bytearray()

    def pad():
        made.extend(bytes(-len(made) % 4))

    for ino, (name, mode, data, (major, minor)) in enumerate(entries, 1):
        fields = [ino, mode, 0, 0, 1, 0, len(data), 0, 0, major, minor, len(name) + 1, 0]
        made.extend(b"070701" + b"".join(b"%08x" % f for f in fields) + name.encode() + b"\0")
        pad()
        made.extend(data)
        pad()
    Path(out).write_bytes(made)


def boot(args, engine, cpus):
    kind = "check" if engine.startswith("check") else engine
    env = {"EMU_X86_CPU": "soft" if kind == "check" else engine}
    if kind == "check":
        env["EMU_X86_CHECK"] = engine.removeprefix("check")
    tests = args.tests.split(",")
    patience = int(BOOT[kind] + SLOWER[kind] * args.seconds * len(tests) + 30)
    binary = args.x86_boot + ("-check" if kind == "check" else "")
    cmd = [binary, args.kernel, "--initrd", args.initramfs, "--mem", "1024", "--cpus", str(cpus), "--timeout", str(patience)]
    cmd += ["--expect", "coherence: over", "--"]
    cmd += [*CMDLINE.split(), f"COHERENCE_SECONDS={args.seconds}", f"COHERENCE_TESTS={args.tests}"]
    print(f"::group::{engine}, {cpus} vCPUs", flush=True)
    log = Path("out") / f"{engine}-{cpus}.log"
    log.parent.mkdir(exist_ok=True)
    began = time.monotonic()
    with log.open("wb") as to:
        try:
            code = subprocess.run(cmd, stdout=to, stderr=to, env={**os.environ, **env}, timeout=patience + 60).returncode
        except subprocess.TimeoutExpired:
            code = "none, killed"
    text = log.read_text(errors="replace")
    print(text, "::endgroup::", sep="\n", flush=True)

    found = {m[1]: (int(m[2]), int(m[3])) for m in re.finditer(r"\b(\w+) rounds (\d+) bad (\d+)", text)}
    page = re.search(r"huge: (.*)", text)
    wrong = []
    for test in tests:
        rounds, bad = found.get(test, (None, None))
        if rounds is None:
            wrong.append(f"{test} didn't finish")
        elif bad or not rounds:
            wrong.append(f"{test}: {bad} wrong answers in {rounds} rounds")
    ended = re.search(r"coherence: ((?:exit|signal) \d+)", text)
    if not ended or ended[1] != "exit 0":
        wrong.append(f"the program's end: {ended[1] if ended else 'never'}, x86_boot's: {code}")
    online = re.search(r"coherence: (\d+) CPUs online", text)
    if not online or int(online[1]) != cpus:
        wrong.append(f"{online[1] if online else 'unknown'} CPUs online")
    says = [line.strip()[:200] for line in text.splitlines() if KERNEL_SAYS.search(line)]
    first = re.search(r"\[ *(\d+\.\d+)\] Run /init", text)
    print(f"{engine}, {cpus} vCPUs: {time.monotonic() - began:.0f} s, /init at {first[1] if first else '?'} s, {'; '.join(wrong) or 'fine'}", flush=True)
    counters = re.findall(r"vcpu\d+ Counters \{.*?\}", text)
    return {"engine": engine, "cpus": cpus, "found": found, "page": page[1] if page else "?", "wrong": wrong, "says": says, "counters": counters}


def run(args):
    model = re.search(r"Model name:\s*(.*)", subprocess.run(["lscpu"], capture_output=True, text=True).stdout)
    model = model[1] if model else "an unnamed CPU"
    done = [boot(args, *(lambda e, _, n: (e, int(n)))(*arm.partition(":"))) for arm in args.arms]
    tests = args.tests.split(",")
    text = [f"## {model}, {os.cpu_count()} CPUs, {args.seconds} s a test", "", "| engine | vCPUs | test | rounds | bad |", "|---|---|---|---|---|"]
    for d in done:
        for test in sorted(tests, key=TESTS.index):
            rounds, bad = d["found"].get(test, ("never", "?"))
            note = f" ({d['page']})" if test == "huge" else ""
            text.append(f"| {d['engine']} | {d['cpus']} | {test}{note} | {rounds} | {bad} |")
    for d in done:
        text += [f"- {d['engine']}, {d['cpus']} vCPUs: WRONG: {w}" for w in d["wrong"]]
        text += [f"- {d['engine']}, {d['cpus']} vCPUs: the kernel: {line}" for line in d["says"][:10]]
        text += [f"- {d['engine']}, {d['cpus']} vCPUs: {line}" for line in d["counters"]]
    print("\n=== TABLE", *text, "=== END", sep="\n", flush=True)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with Path(summary).open("a") as out:
            out.write("\n".join(text) + "\n")
    # `tsc` too: it is reported apart, not excused.
    sys.exit(any(d["wrong"] for d in done))


def main():
    if sys.argv[1:2] == ["pack"] and len(sys.argv) == 5:
        return pack(*sys.argv[2:])
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("what", choices=["run"])
    for name in ("x86_boot", "kernel", "initramfs"):
        parser.add_argument(name)
    parser.add_argument("--seconds", type=float, default=3)
    parser.add_argument("--tests", default=",".join(TESTS))
    parser.add_argument("arms", nargs="+")
    return run(parser.parse_args())


if __name__ == "__main__":
    main()
