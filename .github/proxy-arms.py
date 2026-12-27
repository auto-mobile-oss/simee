#!/usr/bin/env python3
"""Is slowness why ART's proxy race shows more often on simee's own x86-64 CPU than on KVM (#5377)? This lane's branch only, never for main.

A program makes proxy classes while the garbage collector runs. The collector sometimes meets a half-made one and aborts. Run 51986241253
had that about 25 times as often per proxy on our CPU as on KVM, and there each proxy takes about 5 times as long. Four arms, by turns on
one host:

  kvm      KVM as it is
  slowed   KVM, each vCPU thread held to 1 ms of every 7, each by a limit of its own, so that they stop at different moments
  crowded  KVM, with 16 busy processes on the host's 4 CPUs, so that the host takes its CPUs away from the guest at any moment
  soft     simee's own CPU

THE RULE, fixed on 2026-12-26, before the first run. The rate of an arm is its crashes for each proxy made. R of an arm is the rate of
`soft` divided by its rate.

  EXPLAINED  R is at most 3 for slowed or for crowded KVM: slowness, or being stopped at any moment, is enough
  NOT        R is over 10 for both: it isn't, and something else about our CPU makes the race more likely
  OPEN       everything else

Added on 2026-12-27, before the first run too, for what makes a number good enough:

  - `soft` has 10 crashes or more, or there is no verdict.
  - An arm counts if it makes proxies between half and twice as fast as `soft`, else it wasn't as slow as ours. One that doesn't count can't
    say EXPLAINED, and NOT needs both.
  - An arm without a crash gets the rate that 3 crashes would give, the 95% limit, so its R is a lower limit. It can't say EXPLAINED.
  - A crash is a process that ended by SIGABRT or SIGSEGV, with a fatal signal in the log. A round with any other end but DONE counts for
    nothing, its proxies too, and is told.

The 95% interval of each R stands beside it and has no say.

The first run, 52077218630, gave no verdict: 4 crashes on `soft`. Slowed KVM was 2.26 times as fast as `soft`, so it wouldn't have counted.
Before the second run, on 2026-12-27, with those numbers known: `soft` gets 1500 s a turn, the others less, and slowed KVM 1 ms of every 7
instead of 5. The rule stays. The second run is judged alone, without the first one's rounds, and there is no third: if `soft` has under
10 crashes again, the answer is that there is no verdict.

  proxy-arms.py run <host number>    all turns on this host
  proxy-arms.py verdict <dir>...     of the out directories of all hosts
"""

import json
import math
import os
import re
import signal
import subprocess
import sys
import time
from pathlib import Path

ARMS = ("kvm", "slowed", "crowded", "soft")
# Seconds of the program for a turn, of which each arm has two on each host. `soft` makes the fewest proxies, so it needs the most.
TURN = {"kvm": 300, "slowed": 600, "crowded": 600, "soft": 1500}
ROUND = 90
OF = ("Two", "Three", "Long4", "More", "None")
LEAST_CRASHES, EXPLAINED, NOT, NONE_SEEN, SPEED = 10, 3, 10, 3, 2
RUN_US, PERIOD_US, BUSY = 1000, 7000, 16
OUT = Path("out")
GROUP = Path("/sys/fs/cgroup/race")


def sudo_write(path, text):
    subprocess.run(["sudo", "tee", str(path)], input=text.encode(), stdout=subprocess.DEVNULL, check=True)


def slow_down(pid):
    """Puts each vCPU thread in a group of its own, with a limit of its own."""
    names = {t.name: (t / "comm").read_text().strip() for t in Path(f"/proc/{pid}/task").iterdir()}
    vcpus = [tid for tid, name in names.items() if re.fullmatch(r"vcpu\d+", name)]
    if len(vcpus) != 4:
        sys.exit(f"not four vCPU threads: {sorted(names.values())}")
    groups = [GROUP / f"vcpu{n}" for n in range(4)]
    subprocess.run(["sudo", "mkdir", "-p", str(GROUP)], check=True)
    sudo_write("/sys/fs/cgroup/cgroup.subtree_control", "+cpu")
    sudo_write(GROUP / "cgroup.procs", str(pid))
    for group in groups:
        subprocess.run(["sudo", "mkdir", "-p", str(group)], check=True)
        sudo_write(group / "cgroup.type", "threaded")
    sudo_write(GROUP / "cgroup.subtree_control", "+cpu")
    for group, tid in zip(groups, vcpus):
        sudo_write(group / "cpu.max", f"{RUN_US} {PERIOD_US}")
        sudo_write(group / "cgroup.threads", tid)
    return groups


def booted(emu, log, name):
    began = time.monotonic()
    while b"emu: boot completed in" not in log.read_bytes():
        if emu.poll() is not None or time.monotonic() - began > 600:
            print(f"{name}: NO BOOT\n" + log.read_text(errors="replace")[-1500:], flush=True)
            return False
        time.sleep(1)
    return True


def end(emu, name):
    for sig in (signal.SIGINT, signal.SIGKILL):
        if emu.poll() is None:
            emu.send_signal(sig)
        try:
            emu.wait(60)
            return
        except subprocess.TimeoutExpired:
            print(f"{name}: emu didn't end by {sig.name}", flush=True)


def turn(arm, name):
    adb = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", "emulator-5554"]
    env = {**os.environ, "EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64", "EMU_TIMEOUT_MULTIPLIER": "10"}
    if arm == "soft":
        env["EMU_X86_CPU"] = "soft"
    log = OUT / f"{name}.log"
    command = ["./emu", "-avd", "race", "-port", "5554", "-cores", "4", "-no-audio", "-verbose", "-show-kernel"]
    with log.open("wb") as to:
        emu = subprocess.Popen(command, stdout=to, stderr=to, env=env)
    busy, groups, rows = [], [], []
    try:
        if not booted(emu, log, name):
            return rows
        if (b"simee's own x86-64 CPU, not KVM" in log.read_bytes()) != (arm == "soft"):
            sys.exit(f"{name}: the wrong CPU")
        time.sleep(30)
        subprocess.run([*adb, "push", "dex/classes.dex", "/data/local/tmp/race.dex"], check=True, stdout=subprocess.DEVNULL)
        subprocess.run([*adb, "logcat", "-G", "16M"], check=True)
        if arm == "slowed":
            groups = slow_down(emu.pid)
        if arm == "crowded":
            busy = [subprocess.Popen([sys.executable, "-I", "-c", "while True: pass"]) for _ in range(BUSY)]
        until = time.monotonic() + TURN[arm]
        while (left := until - time.monotonic()) > 20 and emu.poll() is None:
            n = len(rows)
            rows.append(one_round(adb, arm, f"{name}-{n}", OF[n % len(OF)], int(min(left, ROUND))))
        for group in groups:
            print(group.name, (group / "cpu.stat").read_text().replace("\n", " "), flush=True)
        return rows
    finally:
        for one in busy:
            one.kill()
        for group in groups:
            sudo_write(group / "cpu.max", "max")
        end(emu, name)


def one_round(adb, arm, name, of, seconds):
    subprocess.run([*adb, "logcat", "-b", "all", "-c"], check=False)
    began = time.monotonic()
    # The exit code is the program's, or 124 for one that hangs.
    command = f"CLASSPATH=/data/local/tmp/race.dex timeout {seconds * 4} app_process /system/bin ProxyRace {of} 12 {seconds}; echo EXIT $?"
    said = subprocess.run([*adb, "shell", command], capture_output=True, check=False).stdout.decode(errors="replace")
    took = time.monotonic() - began
    time.sleep(5)
    log = subprocess.run([*adb, "logcat", "-b", "all", "-d"], capture_output=True, check=False).stdout.decode(errors="replace")
    made = [int(n) for n in re.findall(r"(?:MADE |proxies=)(\d+)", said)]
    code = re.search(r"EXIT (\d+)", said)
    fatal = [line[:200] for line in log.splitlines() if re.search(r"GC tried to mark|Fatal signal", line)]
    how = "done" if "DONE" in said else "crash" if code and code[1] in ("134", "139") and fatal else "other"
    row = {"arm": arm, "name": name, "of": of, "how": how, "exit": code and code[1], "made": max(made, default=0), "seconds": round(took, 1), "fatal": fatal[:2]}
    if how != "done":
        (OUT / f"{name}.logcat").write_text(log)
        (OUT / f"{name}.txt").write_text(said)
    print(json.dumps(row), flush=True)
    return row


def ratio(a, made_a, b, made_b):
    """R and its 95% interval, by the logarithm, for two counts of rare events."""
    r = (a / made_a) / (b / made_b)
    wide = math.exp(1.96 * math.sqrt(1 / a + 1 / b))
    return r, r / wide, r * wide


def verdict(rows):
    lines, arms = [], {}
    for arm in ARMS:
        good = [r for r in rows if r["arm"] == arm and r["how"] != "other"]
        lost = [r["exit"] for r in rows if r["arm"] == arm and r["how"] == "other"]
        crashes, made, seconds = sum(r["how"] == "crash" for r in good), sum(r["made"] for r in good), sum(r["seconds"] for r in good)
        speed = made / seconds if seconds else 0
        arms[arm] = (crashes, made, speed)
        lines.append(f"{arm}: {crashes} crashes in {len(good)} rounds, {made} proxies in {seconds:.0f} s, {speed:.0f} a second; rounds that count for nothing: {lost}")
    ours, made, speed = arms["soft"]
    if ours < LEAST_CRASHES:
        return [*lines, f"VERDICT none: our CPU has {ours} crashes, under {LEAST_CRASHES}"]
    explained, against = False, 0
    for arm in ARMS[:-1]:
        crashes, those, pace = arms[arm]
        if not those:
            lines.append(f"R {arm}: it made nothing")
            continue
        r, low, high = ratio(ours, made, crashes or NONE_SEEN, those)
        counts = arm != "kvm" and speed / SPEED <= pace <= speed * SPEED
        lines.append(f"R {arm}: {'' if crashes else 'at least '}{r:.1f} ({low:.1f} to {high:.1f}), at {pace / speed:.2f} times our speed{'' if counts or arm == 'kvm' else ': DOES NOT COUNT'}")
        explained |= counts and crashes > 0 and r <= EXPLAINED
        against += counts and r > NOT
    return [*lines, f"VERDICT {'EXPLAINED' if explained else 'NOT' if against == 2 else 'OPEN'}"]


def run(host):
    OUT.mkdir(exist_ok=True)
    rows = []
    order = ARMS if host % 2 else ARMS[::-1]
    for n, arms in enumerate((order, order[::-1])):
        for arm in arms:
            rows += turn(arm, f"h{host}-t{n + 1}-{arm}")
            (OUT / "rows.json").write_text(json.dumps(rows))
    print("\n".join(verdict(rows)), flush=True)


if __name__ == "__main__":
    if sys.argv[1] == "run":
        run(int(sys.argv[2]))
    else:
        print("\n".join(verdict([row for d in sys.argv[2:] for row in json.loads((Path(d) / "rows.json").read_text())])))
