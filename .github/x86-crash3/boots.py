#!/usr/bin/env python3
"""Throwaway (#5377): first boots of 35:google_apis_ps16k on KVM, as shipped and without page_shift=14 (real 4 KB pages).

boots.py run <group> <pairs>     boots pairs of both arms, one after the other, the order turning with each pair
boots.py judge <dir>             reads every group's rows.jsonl and applies RULE

RULE, fixed before the first boot. A boot counts when it completed, was watched for WATCH s, and its guest had its arm's page
size. It is bad when a process of Android's runtime died of a SIGSEGV below 0x1000. 36 boots an arm; no more are added.
  void          under 34 counted boots in an arm
  inconclusive  shipped has 6 bad boots or fewer (it had 7 of 18 before)
  needed        Fisher's one-sided p is at most 0.01 and flat has 2 bad boots or fewer: the crashes need the 16 KB emulation
  part          p is at most 0.01, but flat has 3 or more: page size matters and there is another cause
  refuted       p is over 0.01 and flat has 3 bad boots or more
  inconclusive  anything else
"""
import json, os, re, signal, subprocess, sys, time
from math import comb
from pathlib import Path

WATCH, LIMIT, PORT = 90, 300, "5554"
OUT = Path("out")


def adb(*args, limit=60):
    try:
        p = subprocess.run([f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "-s", f"emulator-{PORT}", *args], capture_output=True, timeout=limit)
        return (p.stdout + p.stderr).decode("utf-8", "replace")
    except subprocess.TimeoutExpired as e:
        return (e.stdout or b"").decode("utf-8", "replace") + "\n(timed out)"


def ask(command, limit=60):
    """What `command` prints in the guest, tried again while adb can't say; an answer that never comes ends the job."""
    for _ in range(6):
        got = adb("shell", "{ " + command + "; } 2>&1; echo; echo ASKED", limit=limit)
        if got.rstrip().endswith("ASKED"):
            return got.rstrip()[: -len("ASKED")].strip()
        time.sleep(5)
    sys.exit(f"no answer to {command}: {got[-300:]}")


def bad_processes(tombstones):
    """(process, fault address) of every runtime process that died of a SIGSEGV near null."""
    got = []
    for t in tombstones.split("*** *** *** *** *** *** *** *** *** *** *** *** *** *** *** ***")[1:]:
        name = re.search(r">>> (.+?) <<<", t)
        addr = re.search(r"signal 11 \(SIGSEGV\).*fault addr 0x([0-9a-f]+)", t)
        if name and addr and int(addr[1], 16) < 0x1000 and "libart.so" in t:
            got.append([name[1], "0x" + addr[1].lstrip("0").rjust(1, "0")])
    return got


def boot(emu, arm, name, d):
    d.mkdir(parents=True)
    made = subprocess.run(
        [emu, "-provision", "35", "-tag", "google_apis_ps16k", "-abi", "x86_64", "-channel", "stable", "-create-avd", name,
         "-no-golden", "-cores", "4", "-memory", "4096"], capture_output=True, text=True)
    row = {"arm": arm, "boot_s": None, "note": "" if made.returncode == 0 else (made.stdout + made.stderr)[-300:]}
    # Provisioning has installed adb; the server starts apart, so that no question to a guest starts it.
    subprocess.run([f"{os.environ['ANDROID_HOME']}/platform-tools/adb", "start-server"], capture_output=True)
    line = next(Path(os.environ["ANDROID_HOME"]).glob("system-images/android-35/google_apis_ps16k/x86_64/kernel_cmdline.txt"))
    shipped = line.read_text()
    assert "page_shift=14" in shipped.split(), shipped
    p = None
    try:
        if arm == "flat":
            line.write_text(" ".join(w for w in shipped.split() if w != "page_shift=14") + "\n")
        start = time.monotonic()
        with open(d / "log", "wb") as f:
            # Nothing of the image is changed in memory, in either arm.
            p = subprocess.Popen([emu, "-avd", name, "-port", PORT, "-no-audio", "-verbose", "-show-kernel", "-unmodified-image", "-accel", "on",
                                  "-logcat-output", str(d / "logcat")], stdout=f, stderr=f)
        while time.monotonic() - start < LIMIT and p.poll() is None:
            if m := re.search(r"emu: boot completed in ([\d.]+)s", (d / "log").read_text(errors="replace")):
                row["boot_s"] = float(m[1])
                break
            time.sleep(1)
        if row["boot_s"]:
            time.sleep(WATCH)
        row["page"] = ask("getconf PAGE_SIZE") if row["boot_s"] else ""
        row["shipped_image"] = "boots as shipped" in (d / "log").read_text(errors="replace")
        adb("push", "holes", "/data/local/tmp/holes")
        (d / "holes.txt").write_text(adb("shell", "chmod 755 /data/local/tmp/holes; su 0 sh -c '/data/local/tmp/holes $(grep -l LinearAlloc /proc/[0-9]*/maps | cut -d/ -f3)'", limit=240))
        row["holes"] = [sum(int(n) for n in s) for s in zip(*re.findall(r"^HOLES .* subpages (\d+) (\d+) (\d+)", (d / "holes.txt").read_text(), re.M))]
        (d / "tombstones.txt").write_text(ask("su 0 sh -c 'cat /data/tombstones/tombstone_??'", limit=120) if row["boot_s"] else "")
        row["bad"] = bad_processes((d / "tombstones.txt").read_text())
        row["tombstones"] = len(re.findall(r"^signal ", (d / "tombstones.txt").read_text(), re.M))
        row["alive"] = p.poll() is None
    finally:
        line.write_text(shipped)
        if p and p.poll() is None:
            p.send_signal(signal.SIGINT)
            try:
                p.wait(60)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
        subprocess.run(f"rm -rf {os.environ['ANDROID_AVD_HOME']}/{name}.*", shell=True)
    want = {"shipped": "16384", "flat": "4096"}[arm]
    row["counts"] = bool(row["boot_s"] and row["page"] == want and row["alive"] and row["shipped_image"])
    return row


def run(group, pairs):
    OUT.mkdir(exist_ok=True)
    emu = str(Path("emu").resolve())
    os.environ["EMU_X86_BOARD"] = "native"
    host = re.search(r"model name\s*: (.*)", Path("/proc/cpuinfo").read_text())[1]
    for n in range(pairs):
        for arm in ("shipped", "flat") if (n + group) % 2 else ("flat", "shipped"):
            row = {"group": group, "pair": n, "host": host, **boot(emu, arm, f"b{group}-{n}-{arm}", OUT / f"{group}-{n}-{arm}")}
            print("ROW", json.dumps(row), flush=True)
            with open(OUT / "rows.jsonl", "a") as f:
                f.write(json.dumps(row) + "\n")


def fisher(a, n, b, m):
    k = a + b
    return sum(comb(n, i) * comb(m, k - i) for i in range(a, min(n, k) + 1) if k - i <= m) / comb(n + m, k)


def verdict(a, n, b, m):
    if min(n, m) < 34:
        return "void"
    if a <= 6:
        return "inconclusive"
    if fisher(a, n, b, m) <= 0.01:
        return "needed" if b <= 2 else "part"
    return "refuted" if b >= 3 else "inconclusive"


def judge(d):
    rows = [json.loads(l) for f in sorted(Path(d).rglob("rows.jsonl")) for l in f.read_text().splitlines()]
    at = {arm: [r for r in rows if r["arm"] == arm and r["counts"]] for arm in ("shipped", "flat")}
    a, b = (sum(bool(r["bad"]) for r in at[arm]) for arm in ("shipped", "flat"))
    n, m = len(at["shipped"]), len(at["flat"])
    print(f"shipped {a} bad of {n}, flat {b} bad of {m}, {len(rows) - n - m} boots not counted, p {fisher(a, n, b, m):.4f}: {verdict(a, n, b, m)}")
    for arm, got in at.items():
        print(arm, "holes by subpage 1, 2, 3, per boot:", [r["holes"] for r in got])


if __name__ == "__main__":
    run(int(sys.argv[2]), int(sys.argv[3])) if sys.argv[1] == "run" else judge(sys.argv[2])
