#!/usr/bin/env python3
"""Is slowness why the guest's Vulkan driver refuses more binds on simee's own x86-64 CPU than on KVM (#5377)? Never for main.

vkrace: one thread creates an image, allocates memory and binds the two, another creates and destroys images. The driver looks objects up without
the lock that inserts take. Run 51986219276 (EPYC 9V45, 3 turns each) had refusals about 3.5 times as often per bind on our CPU (2.0 to 5.8), and
KVM made binds 1.4 times as fast. Arms, by turns on each host: kvm; half and quarter, KVM with each vCPU thread held to 2 and 1 ms of every 4 by a
limit of its own; soft, our CPU. The unit is a round of 60 s, as refusals come in clusters.

THE RULE, fixed on 2026-12-29 before the first run. Rate: refused binds over all binds of an arm. R of an arm: soft's rate over its rate. 95% interval:
rounds drawn again within each arm, 10,000 times, seed 1.
  NO VERDICT  soft or kvm has under 30 refusals, or an arm under 10 rounds
  EVEN        R of kvm is under 1.5: there's no difference left to explain
  EXPLAINED   a held arm that makes binds at 0.5 to 2 times soft's speed has R at most 2: being slow or stopped is enough
  NOT         each held arm that counts by its speed, at least one, has its interval above 2
  OPEN        everything else
A round that doesn't end by itself with exit 0 counts for nothing and is told. The run is judged once, all hosts together."""
import json, os, random, re, signal, subprocess, sys, time
from pathlib import Path
ARMS = ("kvm", "half", "quarter", "soft"); HOLD = {"half": 2000, "quarter": 1000}; PERIOD = 4000; ROUNDS = 6; SECONDS = 60
OUT = Path("out"); GROUP = Path("/sys/fs/cgroup/race")

def put(path, text): subprocess.run(["sudo", "tee", str(path)], input=text.encode(), stdout=subprocess.DEVNULL, check=True)

def hold(pid, quota):
    names = {t.name: (t / "comm").read_text().strip() for t in Path(f"/proc/{pid}/task").iterdir()}
    vcpus = [tid for tid, name in names.items() if re.fullmatch(r"vcpu\d+", name)]
    if len(vcpus) != 4: sys.exit(f"not four vCPU threads: {sorted(names.values())}")
    subprocess.run(["sudo", "mkdir", "-p", str(GROUP)], check=True)
    put("/sys/fs/cgroup/cgroup.subtree_control", "+cpu"); put(GROUP / "cgroup.procs", str(pid))
    groups = [GROUP / f"vcpu{n}" for n in range(4)]
    for g in groups:
        subprocess.run(["sudo", "mkdir", "-p", str(g)], check=True); put(g / "cgroup.type", "threaded")
    put(GROUP / "cgroup.subtree_control", "+cpu")
    for g, tid in zip(groups, vcpus): put(g / "cpu.max", f"{quota} {PERIOD}"); put(g / "cgroup.threads", tid)
    return groups

def turn(arm, name):
    adb = [f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", "emulator-5554"]; rows, groups = [], []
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
        subprocess.run([*adb, "push", "vkrace", "/data/local/tmp/vkrace"], check=True, stdout=subprocess.DEVNULL)
        subprocess.run([*adb, "shell", "chmod 755 /data/local/tmp/vkrace"], check=True)
        if arm in HOLD: groups = hold(emu.pid, HOLD[arm])
        for n in range(ROUNDS):
            said = subprocess.run([*adb, "shell", f"timeout 300 /data/local/tmp/vkrace 1 {SECONDS}; echo EXIT $?"], capture_output=True).stdout.decode(errors="replace")
            line = re.search(r"thread 0: (\d+) rounds(.*)", said); code = re.search(r"EXIT (\d+)", said)
            row = {"arm": arm, "name": f"{name}-{n}", "ok": bool(line and code and code[1] == "0"), "binds": int(line[1]) if line else 0,
                   "refused": sum(int(x) for x in re.findall(r"bind failed with -?\d+ (\d+) times", said)), "said": said[-300:]}
            rows.append(row); print(f"BIND {arm} {name}-{n} ok={row['ok']} binds={row['binds']} refused={row['refused']}" + ("" if row["ok"] else " " + repr(said[-300:])), flush=True)
        return rows
    finally:
        for g in groups: put(g / "cpu.max", "max")
        emu.send_signal(signal.SIGINT)
        try: emu.wait(90)
        except subprocess.TimeoutExpired: emu.kill(); emu.wait()

def verdict(rows):
    good = {a: [(r["refused"], r["binds"]) for r in rows if r["arm"] == a and r["ok"]] for a in ARMS}
    rate = lambda x: sum(a for a, _ in x) / max(1, sum(b for _, b in x))
    speed = lambda a: sum(b for _, b in good[a]) / max(1, len(good[a]))
    for a in ARMS: print(f"BIND {a}: {sum(x for x, _ in good[a])} refused of {sum(b for _, b in good[a])} binds, {len(good[a])} rounds, {sum(r['arm'] == a and not r['ok'] for r in rows)} not counted")
    if any(len(g) < 10 for g in good.values()) or min(sum(x for x, _ in good[a]) for a in ("soft", "kvm")) < 30: return "NO VERDICT"
    pick = random.Random(1); r = {}
    for a in ARMS[:-1]:
        many = []
        for _ in range(10000):
            s = rate(pick.choices(good["soft"], k=len(good["soft"]))); o = rate(pick.choices(good[a], k=len(good[a])))
            many.append(s / o if o else float("inf"))
        many.sort(); r[a] = (rate(good["soft"]) / rate(good[a]) if rate(good[a]) else float("inf"), many[250], many[9749])
        print(f"BIND R {a}: {r[a][0]:.2f} ({r[a][1]:.2f} to {r[a][2]:.2f}), at {speed(a) / speed('soft'):.2f} times soft's speed")
    if r["kvm"][0] < 1.5: return "EVEN"
    counts = [a for a in HOLD if 0.5 <= speed(a) / speed("soft") <= 2]
    if any(r[a][0] <= 2 for a in counts): return "EXPLAINED"
    return "NOT" if counts and all(r[a][1] > 2 for a in counts) else "OPEN"

if __name__ == "__main__":
    if sys.argv[1] == "run":
        OUT.mkdir(exist_ok=True); rows = []; order = ARMS if int(sys.argv[2]) % 2 else ARMS[::-1]
        for n, arms in enumerate((order, order[::-1])):
            for arm in arms:
                rows += turn(arm, f"h{sys.argv[2]}-t{n + 1}-{arm}"); (OUT / "rows.json").write_text(json.dumps(rows))
    else: rows = [r for d in sys.argv[2:] for r in json.loads((Path(d) / "rows.json").read_text())]
    print("BIND VERDICT" + (" of this host alone, doesn't count" if sys.argv[1] == "run" else ""), verdict(rows))
