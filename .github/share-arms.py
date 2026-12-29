#!/usr/bin/env python3
"""Is the race's share of the time why the guest's Vulkan driver refuses more binds on simee's own x86-64 CPU (#5377)? Never for main.

Run 52605680056: 11.7 times as many a bind as KVM, 7.2 times KVM held to our speed by stopping its vCPUs. The guess: our CPU runs the guest's code
several times slower but waits for the renderer no longer, so a lookup and a change of the same table meet more often. share.cpp has such a race with
waits of a length that is given, and works out the share from what a lookup and a change take alone. Two arms by turns on each host, kvm and soft.

THE RULE, fixed on 2026-12-29 before the first run in a guest. q of an arm and a wait: missed lookups over lookups, over the share. For each host and
wait: Q = q of soft over q of kvm. The verdict takes the geometric mean of Q over all hosts and waits, and its 95% interval, rounds drawn again within
each arm, host and wait, 10,000 times, seed 1.
  NO VERDICT    an arm has under 100 misses on a host, or KVM's own q differs by more than 3 times between two waits (then the share says too little)
  SHARE         the mean is at most 2 and the interval's end at most 3: at the same share our CPU misses no more than that
  NOT SHARE     the interval begins above 3
  OPEN          everything else
SHARE says that this race needs no fault of ours. That the driver's rate comes from it needs one thing more, told beside it: soft's lookup and change
together take at least 4 times KVM's. A round that doesn't end with exit 0 counts for nothing and is told."""
import json, math, os, random, re, signal, statistics, subprocess, sys, time
from pathlib import Path
ARMS = ("kvm", "soft"); WAITS = (1000, 2000, 4000); ROUNDS = 4; SECONDS = 40
OUT = Path("out")

def turn(arm, name):
    adb = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", "emulator-5554"]; rows = []
    env = {**os.environ, "EMU_TIMEOUT_MULTIPLIER": "10", "EMU_X86_CPU": "soft" if arm == "soft" else "kvm"}
    log = OUT / f"{name}.log"
    with log.open("wb") as to:
        emu = subprocess.Popen(["./emu", "-avd", "race", "-port", "5554", "-cores", "4", "-no-audio", "-verbose", "-show-kernel"], stdout=to, stderr=to, env=env)
    try:
        began = time.monotonic()
        while b"emu: boot completed in" not in log.read_bytes():
            if emu.poll() is not None or time.monotonic() - began > 600:
                print(f"{name}: NO BOOT\n" + log.read_text(errors="replace")[-1500:], flush=True); return rows
            time.sleep(1)
        time.sleep(30)
        subprocess.run([*adb, "push", "share", "/data/local/tmp/share"], check=True, stdout=subprocess.DEVNULL)
        subprocess.run([*adb, "shell", "chmod 755 /data/local/tmp/share"], check=True)
        for n in range(ROUNDS):
            for wait in WAITS:
                said = subprocess.run([*adb, "shell", f"timeout 200 /data/local/tmp/share {wait} {SECONDS}; echo EXIT $?"], capture_output=True).stdout.decode(errors="replace")
                m = re.search(r"lookups=(\d+) missed=(\d+) look=([\d.]+) change=([\d.]+) cycle=(\d+) share=([\d.]+)", said); code = re.search(r"EXIT (\d+)", said)
                ok = bool(m and code and code[1] == "0")
                rows.append({"host": name.split("-")[0], "arm": arm, "wait": wait, "ok": ok, **({k: float(v) for k, v in zip(("lookups", "missed", "look", "change", "cycle", "share"), m.groups())} if ok else {"said": said[-300:]})})
                print("SHARE", name, n, json.dumps(rows[-1]), flush=True)
        return rows
    finally:
        emu.send_signal(signal.SIGINT)
        try: emu.wait(90)
        except subprocess.TimeoutExpired: emu.kill(); emu.wait()

def verdict(rows):
    good = {}
    for r in rows:
        if r["ok"]: good.setdefault((r["host"], r["wait"], r["arm"]), []).append(r)
    print("SHARE not counted:", sum(not r["ok"] for r in rows))
    q = lambda x: (sum(r["missed"] for r in x) + 0.5) / sum(r["lookups"] * r["share"] for r in x)
    hosts = sorted({r["host"] for r in rows}); mean = lambda f: math.exp(sum(map(math.log, f)) / len(f)); bad = False
    if len(good) != len(hosts) * len(WAITS) * 2: return "NO VERDICT"
    for h in hosts:
        for a in ARMS:
            qs = [q(good[h, w, a]) for w in WAITS]; missed = sum(r["missed"] for w in WAITS for r in good[h, w, a])
            took = statistics.median(r["look"] + r["change"] for w in WAITS for r in good[h, w, a])
            print(f"SHARE {h} {a}: {missed:.0f} missed, q by wait {[round(x, 4) for x in qs]}, a lookup and a change {took:.0f} ns")
            bad |= missed < 100 or (a == "kvm" and max(qs) > 3 * min(qs))
    pick = random.Random(1); keys = [(h, w) for h in hosts for w in WAITS]
    at = mean([q(good[h, w, "soft"]) / q(good[h, w, "kvm"]) for h, w in keys])
    many = sorted(mean([q(pick.choices(good[h, w, "soft"], k=len(good[h, w, "soft"]))) / q(pick.choices(good[h, w, "kvm"], k=len(good[h, w, "kvm"]))) for h, w in keys]) for _ in range(10000))
    print(f"SHARE Q {at:.2f} ({many[250]:.2f} to {many[9749]:.2f})")
    if bad: return "NO VERDICT"
    return "SHARE" if at <= 2 and many[9749] <= 3 else "NOT SHARE" if many[250] > 3 else "OPEN"

if __name__ == "__main__":
    if sys.argv[1] == "run":
        OUT.mkdir(exist_ok=True); rows = []; order = ARMS if int(sys.argv[2]) % 2 else ARMS[::-1]
        for n, arms in enumerate((order, order[::-1])):
            for arm in arms:
                rows += turn(arm, f"h{sys.argv[2]}-t{n + 1}-{arm}"); (OUT / "rows.json").write_text(json.dumps(rows))
    else: rows = [r for d in sys.argv[2:] for r in json.loads((Path(d) / "rows.json").read_text())]
    print("SHARE VERDICT" + (" of this host alone, doesn't count" if sys.argv[1] == "run" else ""), verdict(rows))
