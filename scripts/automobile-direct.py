#!/usr/bin/env python3
"""AutoMobile's harness list made of simee, with no AutoMobile (#4749).

    python3 -I scripts/automobile-direct.py <emulator-PORT | simulator UDID> [--gate deny|record|off]
        [--only REGEX] [--markdown] [--out DIR]

Every distinct call of scripts/automobile-harness-android.sh (an `emulator-` serial) or
scripts/automobile-harness.sh (a simulator) is one row: the simee method that does the job, called
with `backend: native` where it takes a backend, and its effect then read back from the device by
something that isn't simee (the real adb or simctl, the page a browser shows, the picture, ffprobe).
A row is
  pass           the call worked and the device shows it
  fail           the call failed, its effect is missing, or simee reached for a stock tool on the way
  no method      simee has nothing that does it; the reason names the issue
  not read back  the call answered and nothing outside simee can tell whether it did anything
Only `pass` counts, and the exit status is 0 only when every row passes.

It starts its own `simee serve` ($SIMEE, else this checkout's release build) on a private socket, by
default under scripts/automobile-gate.sh run --simee: any adb, simctl, devicectl or xctrace call simee
makes is refused, logged and fails the row that was running (but for its background listing of the
installed runtimes, counted at the end). --gate record lets those calls run and
still fails the row; --gate off records nothing. The read-back side runs the real tools by itself.
The rows are in scripts/automobile-direct/{android,ios}.py; it leaves results.tsv, the gate log
and the server's log in --out (default: a new directory under $TMPDIR).

It changes the device as it goes (calls, messages, rotation, a PIN) and puts back what it can: give
it a device of its own.
"""

import argparse
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.join(HERE, "automobile-direct"))
sys.dont_write_bytecode = True

import core  # noqa: E402


def arguments():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("device")
    p.add_argument("--gate", choices=["deny", "record", "off"], default="deny")
    p.add_argument("--only", default="")
    p.add_argument("--markdown", action="store_true")
    p.add_argument("--out")
    return p.parse_args()


def gated(args):
    """Runs this script again under the gate, once."""
    if args.gate == "off" or os.environ.get("SIMEE_GATE_SIMEE"):
        return
    gate = [os.path.join(HERE, "automobile-gate.sh"), "run", *(["--record"] if args.gate == "record" else []), "--simee", "--"]
    env = {**os.environ, "SIMEE_GATE_LOG": os.path.join(args.out, "gate.jsonl")}
    argv = [sys.executable, "-I", os.path.abspath(__file__), *sys.argv[1:], "--out", args.out]
    sys.exit(subprocess.run([*gate, *argv], env=env).returncode)


def serve(out):
    """This run's own `simee serve`, and its socket."""
    simee = os.environ.get("SIMEE") or os.path.join(os.path.dirname(HERE), "target/release/simee")
    if not os.path.exists(simee):
        sys.exit(f"no simee at {simee}: cargo build --release -p simee -p simee-emu, or set SIMEE")
    # A socket's path holds about 100 bytes: not under --out.
    folder = tempfile.mkdtemp(prefix="simee-direct-", dir="/tmp")
    path = os.path.join(folder, "s.sock")
    log = open(os.path.join(out, "serve.log"), "wb")
    server = subprocess.Popen([simee, "serve"], env={**os.environ, "SIMEE_SOCKET": path}, stdout=log, stderr=log)
    end = time.monotonic() + 20
    while not os.path.exists(path):
        if server.poll() is not None or time.monotonic() > end:
            server.kill()
            sys.exit(f"simee serve did not start: {out}/serve.log")
        time.sleep(0.05)
    return server, folder, path


def main():
    args = arguments()
    args.out = args.out or tempfile.mkdtemp(prefix="simee-direct-run.")
    os.makedirs(args.out, exist_ok=True)
    gated(args)
    if args.device.startswith("emulator-"):
        import android as platform
    else:
        import ios as platform
    began = time.monotonic()
    server, folder, path = serve(args.out)
    page = core.Page()
    results, device = [], None
    try:
        simee = core.Simee(path, platform.Device.platform, args.device)
        device = platform.Device(args.device, simee, page, args.out)
        for row in platform.rows.all:
            if not re.search(args.only, row.tool):
                continue
            result, why, ms = core.run_row(row, device, os.environ.get("SIMEE_GATE_LOG"))
            results.append((row.tool, row.method, result, ms, why))
            if not args.markdown:
                print(f"{row.tool[:72]:<72} {result:<13} {ms:6} ms  {why}", flush=True)
    finally:
        if device:
            device.close()
        page.close()
        server.send_signal(signal.SIGINT)
        try:
            server.wait(10)
        except subprocess.TimeoutExpired:
            server.kill()
        shutil.rmtree(folder, ignore_errors=True)
    with open(os.path.join(args.out, "results.tsv"), "w", encoding="utf-8") as f:
        f.write("tool\tmethod\tresult\tms\twhy\n")
        f.writelines("\t".join(map(str, r)) + "\n" for r in results)
    if args.markdown:
        print(core.markdown(results))
    gate = {"deny": "stock tools refused", "record": "stock tools recorded", "off": "no gate"}[args.gate]
    print(f"== simee, called directly ({gate}): {core.totals(results)}, {time.monotonic() - began:.0f} s", file=sys.stderr)
    aside = sum(map(core.housekeeping, core.gate_calls(os.environ.get("SIMEE_GATE_LOG"))))
    if aside:
        print(f"not counted: {aside} `simctl runtime list` calls simee serve made for its storage figures", file=sys.stderr)
    print(f"logs: {args.out}", file=sys.stderr)
    return 0 if results and all(r[2] == core.PASS for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
