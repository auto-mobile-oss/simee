#!/usr/bin/env python3
"""Compares `ui_updates`' per-composable counts with the app's own, on a screen where one change
recomposes many composables (tests/compose-sample's FanOutActivity).

  python3 -I tests/compose-sample/fanout.py SERIAL PACKAGE [--simee PATH] [--socket PATH] [--mapping FILE] [--changes N] [--runs N]

The app must be installed and `simee serve` running. Each run starts the activity, opens a window over all its changes, and
prints a row per composable: runs by the app's own count, updates and skips by simee's. Exit 1 when
any count differs. docs/research/compose-inspector.md has the results.
"""

import argparse
import json
import os
import re
import subprocess
import sys
import time

ACTIVITY = "dev.simee.composesample.FanOutActivity"
WAIT_MS = 5000
INTERVAL_MS = 200


def adb(serial, *args):
    home = os.environ.get("ANDROID_HOME", os.path.expanduser("~/Library/Android/sdk"))
    command = [os.path.join(home, "platform-tools", "adb"), "-s", serial, *args]
    return subprocess.run(command, capture_output=True, text=True, check=True).stdout


def run(args):
    adb(args.serial, "shell", "am", "force-stop", args.package)
    adb(args.serial, "logcat", "-c")
    extras = ["--ei", "changes", str(args.changes), "--ei", "interval", str(INTERVAL_MS), "--ei", "wait", str(WAIT_MS)]
    adb(args.serial, "shell", "am", "start", "-W", "-n", f"{args.package}/{ACTIVITY}", *extras)
    # The window opens on a composed, still screen and closes after the last change.
    time.sleep(1.5)
    call = {
        "device": args.serial,
        "app": args.package,
        "duration_s": (WAIT_MS + (args.changes + 5) * INTERVAL_MS) / 1000,
        "top": 100,
    }
    if args.mapping:
        call["mapping"] = os.path.abspath(args.mapping)
    socket = ["--socket", args.socket] if args.socket else []
    out = subprocess.run([args.simee, "call", *socket, "ui_updates", json.dumps(call)], capture_output=True, text=True)
    if out.returncode != 0:
        sys.exit(f"ui_updates: {out.stderr.strip() or out.stdout.strip()}")
    report = json.loads(out.stdout)
    log = adb(args.serial, "logcat", "-d", "-v", "raw", "-s", "SIMEE_FANOUT:I")
    ends = [line for line in log.splitlines() if line.startswith("end ")]
    if not ends:
        sys.exit("the app hasn't logged its counts; is the window too short?")
    truth = {k: int(v) for k, v in re.findall(r"(\w+)=(\d+)", ends[-1])}
    changes = truth.pop("changes")
    return changes, truth, report


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("serial")
    parser.add_argument("package")
    parser.add_argument("--simee", default="simee")
    parser.add_argument("--socket")
    parser.add_argument("--mapping")
    parser.add_argument("--changes", type=int, default=20)
    parser.add_argument("--runs", type=int, default=1)
    args = parser.parse_args()
    wrong = 0
    for i in range(args.runs):
        changes, truth, report = run(args)
        nodes = {}
        for node in report["nodes"]:
            seen = nodes.setdefault(node["name"], [0, 0, set()])
            seen[0] += node["updates"]
            seen[1] += node["skips"] or 0
            seen[2].add(f"{node['file']}:{node['line']}")
        print(f"run {i + 1}: {changes} changes, {report['duration_ms']} ms")
        for name in sorted(set(truth) | {"Bystander"} | (set(nodes) & {"Row", "Column", "BasicText"})):
            updates, skips, where = nodes.get(name, [0, 0, set()])
            own = truth.get(name)
            verdict = "" if own is None and name != "Bystander" else ("same" if (own or 0) == updates else "DIFFERS")
            wrong += verdict == "DIFFERS"
            shown = "-" if own is None else own
            print(f"  {name:14} app {shown!s:>5}  updates {updates:>5}  skips {skips:>5}  {verdict:8} {' '.join(sorted(where))}")
        others = {n: v[0] for n, v in nodes.items() if n not in truth and v[0]}
        print(f"  other nodes: {others}")
        for limit in report["limits"]:
            print(f"  limit: {limit}")
    sys.exit(1 if wrong else 0)


if __name__ == "__main__":
    main()
