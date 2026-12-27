#!/usr/bin/env python3
"""Two counts in boots of API 36 on simee's own x86-64 CPU, and what they decide. This lane's branch only, never for main.

Three arms of one build, by environment:
  main   nothing set
  tell   EMU_X86_TELL=region: the vCPUs are told to forget retired blocks once a region, not once for 500 blocks
  exits  EMU_X86_EXITS=1: of each block that is cleared out, which exits were taken

Each arm boots a disk that never booted, and a copy of one that a first boot on this CPU left and that settled for 20 s. Nothing here
compares seconds. The rules below were written before the first run, and nothing in them changes after it.
"""

import json
import os
import re
import shutil
import signal
import statistics
import subprocess
import sys
import time
from pathlib import Path

# Orders that name what goes are dropped if one order a region doesn't save so many lookups, summed over the vCPUs, at the median of
# the rounds: in first boots and in second boots, each on its own.
LOOKUPS_SAVED = 3_000_000
# Translating the blocks that follow in the page together is dropped if fewer of the cleared blocks' exits inside their page were ever
# taken, in first and in second boots, each on its own. Printed beside it, without a say: the same share of the exits whose target had no
# block yet, which are the ones that would be translated early.
TAKEN = 0.65

ROUNDS = 2
# The count of exits is one of many millions: one round. Its lookups say whether counting changes anything.
ARMS = {"main": ({}, ROUNDS), "tell": ({"EMU_X86_TELL": "region"}, ROUNDS), "exits": ({"EMU_X86_EXITS": "1"}, 1)}
SETTINGS = {"main": "tell=500 exits=false", "tell": "tell=region exits=false", "exits": "tell=500 exits=true"}
TIMEOUT = 600

AVDS = Path(os.environ["ANDROID_AVD_HOME"])
ADB = f"{os.environ['ANDROID_HOME']}/platform-tools/adb"
OUT = Path("out")
COMPLETED = b"emu: boot completed in"
ON_SOFT = "emu: guest CPU is simee's own x86-64 CPU, not KVM, on simee's own x86 board"
WAYS = ("same page", "behind a call in the page", "other page")


def restore(kept):
    shutil.rmtree(AVDS / "bench.avd", ignore_errors=True)
    subprocess.run(["cp", "-a", "--sparse=always", AVDS / kept, AVDS / "bench.avd"], check=True)


def read(text):
    """The counters of all vCPUs, and what the cache counted."""
    line = re.findall(r"(?m)^emu: simee's own x86-64 CPU: (.*)$", text)
    cache = re.findall(r"(?m)^x86-counts: (tell=\S+ exits=\S+); tells (\d+) (\d+); cleared blocks (\d+); (.*)$", text)
    if len(line) != 1 or len(cache) != 1:
        return None
    each = re.findall(r"vcpu(\d+) Counters \{(.*?)(?=; vcpu\d|$)", line[0])
    found = {"vcpus": len(each)}
    for key in ("lookups", "blocks", "entries", "evictions", "invalidated", "tlb_misses", "interpreted"):
        found[key] = sum(int(re.search(rf"\b{key}: (\d+)", c)[1]) for _, c in each)
    how, retire, all_of, cleared, ways = cache[0]
    found |= {"set": how, "orders": int(all_of), "orders for retired blocks": int(retire), "cleared": int(cleared)}
    for way in WAYS:
        said = re.search(rf"{way} Way \{{ (.*?) \}}", ways)[1]
        found[way] = {k: int(v) for k, v in re.findall(r"(\w+): (\d+)", said)}
    return found


def boot(name, arm, settle=False):
    log = OUT / f"{name}.log"
    env = {**os.environ, "EMU_X86_BOARD": "native", "EMU_QEMU": "/nonexistent/qemu-system-x86_64", "EMU_X86_CPU": "soft", **ARMS[arm][0]}
    began = time.monotonic()
    with log.open("wb") as to:
        run = subprocess.Popen(["bins/emu", "-avd", "bench", "-port", "5554", "-cores", "4", "-no-audio", "-verbose", "-show-kernel"], stdout=to, stderr=to, env=env)
    while COMPLETED not in log.read_bytes() and run.poll() is None and time.monotonic() - began < TIMEOUT:
        time.sleep(0.1)
    took = round(time.monotonic() - began, 1)
    booted = COMPLETED in log.read_bytes()
    if settle and booted:
        time.sleep(20)
        subprocess.run([ADB, "-s", "emulator-5554", "shell", "sync"], timeout=60, check=True)
    for sig in (signal.SIGINT, signal.SIGKILL):
        if run.poll() is None:
            run.send_signal(sig)
        try:
            run.wait(60)
            break
        except subprocess.TimeoutExpired:
            print(f"{name}: emu didn't end by {sig.name}", flush=True)
    text = log.read_text(errors="replace")
    row = read(text)
    cpu = re.findall(r"(?m)^emu: guest CPU .*$", text)
    good = booted and row and row["vcpus"] == 4 and row["set"] == SETTINGS[arm] and any(line.startswith(ON_SOFT) for line in cpu)
    if not good:
        print(f"{name}: NOT COUNTED: booted {booted}, {cpu}, {row}", flush=True)
        print("\n".join(line[:300] for line in text.splitlines()[-30:]), flush=True)
        return None
    print(f"{name}: {took} s, {json.dumps(row)}", flush=True)
    return row


def verdicts(rows):
    """The lines to print. `rows`: what each boot counted, by (boot, arm)."""
    lines = []
    decided = {"orders": [], "together": []}
    for which in ("first", "second"):
        main, tell = ([r["lookups"] for r in rows.get((which, arm), [])] for arm in ("main", "tell"))
        if len(main) == len(tell) == ROUNDS:
            saved = statistics.median(main) - statistics.median(tell)
            decided["orders"].append(saved >= LOOKUPS_SAVED)
            orders = [statistics.median(r["orders"] for r in rows[which, arm]) for arm in ("main", "tell")]
            lines.append(f"ORDERS {which} boot: lookups {main} against {tell}, {saved / 1e6:.2f} million fewer; orders {orders[0]:.0f} against {orders[1]:.0f}")
        for row in rows.get((which, "exits"), []):
            same = row["same page"]
            shares = (same["taken"] / max(same["all"], 1), same["new_taken"] / max(same["new"], 1))
            decided["together"].append(shares[0] >= TAKEN)
            lines.append(f"EXITS {which} boot: {row['cleared']} blocks cleared; taken inside the page {shares[0]:.1%} of {same['all']}, and {shares[1]:.1%} of the {same['new']} whose target had no block")
            for way in WAYS:
                w = row[way]
                lines.append(f"  {way}: {w}")
            lines.append(f"  lookups {row['lookups']} beside {main} without this count")
    for what, passed in decided.items():
        lines.append(f"VERDICT {what}: {'no verdict, boots are missing' if len(passed) != 2 else 'goes on' if all(passed) else 'DROP'}")
    return lines


def run(which_rounds):
    OUT.mkdir(exist_ok=True)
    (AVDS / "bench.avd").rename(AVDS / "bench.new")
    restore("bench.new")
    if boot("settled", "main", settle=True) is None:
        sys.exit("the boot that makes the disk of the second boots failed")
    (AVDS / "bench.avd").rename(AVDS / "bench.kept")
    rows = {}
    for n in which_rounds:
        arms = [arm for arm, (_, rounds) in ARMS.items() if n < rounds]
        for which, kept in (("first", "bench.new"), ("second", "bench.kept")):
            for arm in arms if n % 2 == 0 else reversed(arms):
                restore(kept)
                row = boot(f"{which}-{arm}-{n + 1}", arm)
                if row:
                    rows.setdefault((which, arm), []).append(row)
    (OUT / "rows.json").write_text(json.dumps({" ".join(k): v for k, v in rows.items()}))
    if len(which_rounds) == ROUNDS:
        print("\n".join(verdicts(rows)), flush=True)


def together(files):
    """The verdicts of rounds that ran on hosts of their own: each round has all its arms on one host."""
    rows = {}
    for f in files:
        for k, v in json.loads(Path(f).read_text()).items():
            rows.setdefault(tuple(k.split(" ")), []).extend(v)
    print("\n".join(verdicts(rows)), flush=True)


if __name__ == "__main__":
    # Nothing: all rounds. `round N`: that one, from 1. `verdict FILE...`: of the rows.json of the rounds.
    if sys.argv[1:2] == ["verdict"]:
        together(sys.argv[2:])
    elif sys.argv[1:2] == ["round"]:
        run([int(sys.argv[2]) - 1])
    else:
        run(range(ROUNDS))
