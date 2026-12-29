#!/usr/bin/env python3
"""Reference pictures of the platform look of prototypes (#4074).

    scripts/prototype-goldens.py --socket SOCK --device ID --set ios-27.2 --app BUNDLE_ID           # compare
    scripts/prototype-goldens.py --socket SOCK --device ID --set ios-27.2 --app BUNDLE_ID --record  # record them

Shows each screen of ondevice/goldens/prototype/screens.json on a device through a running
`simee serve --socket SOCK` and compares it with
ondevice/goldens/prototype/<set>/<screen>-<mode>.png. The pictures are a third of the screen's size. The status bar and the home indicator
are left out, and a picture may differ in up to 0.5% of its pixels. On iOS, name an installed app to
launch; the server needs this checkout's agent in SIMEE_PROTOTYPE_AGENT. Android needs none.

A picture that differs is written to --out. Record again only after looking at the new pictures: a golden
says what was right on the day it was recorded. Exit 1: a picture differs or is missing.
"""

import argparse
import json
import os
import pathlib
import struct
import subprocess
import sys
import tempfile
import time

GOLDENS = pathlib.Path(__file__).resolve().parent.parent / "ondevice/goldens/prototype"
SCALE = 1 / 3
PIXEL_RATIO = 0.005


def size(png):
    """Width and height from a PNG's header."""
    with open(png, "rb") as f:
        head = f.read(24)
    if head[:8] != b"\x89PNG\r\n\x1a\n":
        raise ValueError(f"{png} is no PNG")
    return struct.unpack(">II", head[16:24])


def masks(width, height):
    """The status bar at the top and the home indicator at the bottom, on any phone."""
    top, bottom = round(height * 0.075), round(height * 0.025)
    return [
        {"x": 0, "y": 0, "width": width, "height": top},
        {"x": 0, "y": height - bottom, "width": width, "height": bottom},
    ]


class Device:
    def __init__(self, args):
        self.args = args

    def call(self, method, **params):
        command = [self.args.simee, "call", "--socket", self.args.socket, method]
        command.append(json.dumps({"device": self.args.device, **params}))
        done = subprocess.run(command, capture_output=True, text=True, check=False)
        if done.returncode != 0:
            raise SystemExit(f"{method}: {(done.stderr or done.stdout).strip()[:600]}")
        return json.loads(done.stdout) if done.stdout.strip() else {}


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--simee", default="simee")
    parser.add_argument("--socket", required=True)
    parser.add_argument("--device", required=True)
    parser.add_argument("--app", help="iOS: the bundle id of an installed app to launch")
    parser.add_argument("--set", required=True, help="the folder of pictures: ios-27.2, ios-26.5, android-37")
    parser.add_argument("--record", action="store_true")
    parser.add_argument("--only", help="one screen's name")
    parser.add_argument("--out", help="where pictures that differ go (default: a new temporary folder)")
    args = parser.parse_args()
    device = Device(args)
    folder = GOLDENS / args.set
    if args.record:
        folder.mkdir(parents=True, exist_ok=True)
    out = pathlib.Path(args.out or tempfile.mkdtemp(prefix="prototype-goldens-"))
    out.mkdir(parents=True, exist_ok=True)
    screens = [s for s in json.loads((GOLDENS / "screens.json").read_text())["screens"] if args.only in (None, s["name"])]
    if not screens:
        raise SystemExit(f"no screen is named {args.only}")
    if args.app:
        device.call("prototype_launch", bundle_id=args.app)
    bad = 0
    for screen in screens:
        for mode in screen["modes"]:
            name = f"{screen['name']}-{mode}.png"
            spec = {**screen["spec"], "theme": {**screen["spec"]["theme"], "mode": mode}}
            device.call("prototype", action="show", spec=spec)
            time.sleep(1.5)
            golden, shot = folder / name, out / name
            device.call("screenshot", path=str(golden if args.record else shot), scale=SCALE)
            if args.record:
                print(f"recorded {golden} ({golden.stat().st_size // 1024} KiB)", flush=True)
                continue
            if not golden.exists():
                bad += 1
                print(f"MISSING  {name}: {golden}", flush=True)
                continue
            result = device.call(
                "screenshot_compare", a=str(golden), b=str(shot), mask=masks(*size(golden)), pixel_ratio=PIXEL_RATIO
            )
            same = result.get("same") is True
            print(f"{'same     ' if same else 'DIFFERENT'} {name} {json.dumps({k: v for k, v in result.items() if isinstance(v, (int, float))})}", flush=True)
            if same:
                os.remove(shot)
            else:
                bad += 1
    if not args.record:
        print(f"{bad} differ" + (f"; see {out}" if bad else ""))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
