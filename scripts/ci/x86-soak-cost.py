#!/usr/bin/env python3
"""What another emu costs, or gains, its renderer included: boots, swipes and pages, every arm in every round.

  x86-soak-cost.py run --emu EMU --app APK --out DIR --arms "kvm kvm+ref2" --rounds N [--minutes N] [--image ...]
  x86-soak-cost.py table DIR...

A round gives each arm a new AVD: its first boot, launcher swipes, scrolling Settings, --pages of the app's page, and a
second boot. The next round takes the arms the other way round, so that a host that gets slower is slower for all.
Each line of DIR/cost.jsonl is one figure. `table` gives each arm's median and range, and the median of what
`+ref2` or `+fork1` changed within a round, against the same arm without it. `+ref2` runs the emu in ref2/ beside EMU,
`+fork1` draws with the renderer in bin/fork1/lib64.
"""

import argparse
import importlib.util
import json
import os
import re
import shutil
import statistics
import sys
import time
from pathlib import Path

spec = importlib.util.spec_from_file_location("x86_soak", Path(__file__).with_name("x86-soak.py"))
soak = importlib.util.module_from_spec(spec)
spec.loader.exec_module(soak)

ORDER = ("first boot, s", "second boot, s", "launcher swipes", "settings scroll", "WebView page")


def frames(text):
    """What `dumpsys gfxinfo <package>` counted: frames, percent janky, and the median and 90th percentile in ms."""
    wanted = (r"Total frames rendered: (\d+)", r"Janky frames: \d+ \(([0-9.]+)%", r"50th percentile: (\d+)ms", r"90th percentile: (\d+)ms")
    got = [re.search(w, text) for w in wanted]
    return tuple(float(m[1]) for m in got) if all(got) else None


def cpu_seconds(stat):
    """User and system time in a /proc/<pid>/stat, in ticks. The name in it may have spaces."""
    fields = stat.rpartition(")")[2].split()
    return int(fields[11]) + int(fields[12])


class Cost(soak.Soak):
    def stuck(self, why="stuck"):
        """A page that hangs is counted here and looked into elsewhere."""

    def swipes(self, what, package, n, put):
        def do():
            width, height = soak.shape(self.shell("dumpsys window displays")) or (540, 960)
            x, low, high = width // 2, height * 80 // 100, height * 30 // 100
            self.shell(f"dumpsys gfxinfo {package} reset > /dev/null")
            stat, began = Path(f"/proc/{self.emu.pid}/stat"), time.monotonic()
            before = cpu_seconds(stat.read_text())
            there = f"input swipe {x} {low} {x} {high} 250; sleep 0.5; input swipe {x} {high} {x} {low} 250; sleep 0.5"
            self.shell(f"for i in $(seq {n}); do {there}; done")
            used, took = (cpu_seconds(stat.read_text()) - before) / os.sysconf("SC_CLK_TCK"), time.monotonic() - began
            got = frames(self.shell(f"dumpsys gfxinfo {package}"))
            if not got or not got[0]:
                return False, f"no frames in gfxinfo of {package}"
            count, janky, p50, p90 = got
            put(f"{what}: frames a second", count / took)
            put(f"{what}: emu CPU, ms a frame", used * 1000 / count)
            put(f"{what}: frame time p50, ms", p50)
            put(f"{what}: frame time p90, ms", p90)
            put(f"{what}: janky, %", janky)
            return True, f"{count:.0f} frames in {took:.0f} s"

        return self.step(what, 60, do)

    def measure(self, pages, put):
        if not self.provision():
            raise soak.Gone("no AVD")
        self.start_clock()
        self.start()
        put("first boot, s", self.boot_took)
        self.until = self.work_end
        home = self.shell("cmd package resolve-activity --brief -c android.intent.category.HOME -a android.intent.action.MAIN", 60 * self.slow)
        self.shell("input keyevent KEYCODE_HOME", 60 * self.slow)
        time.sleep(3)
        self.swipes("launcher swipes", soak.last_line(home).split("/")[0], 8, put)

        def settings():
            return soak.started(self.shell("am start -S -W -n com.android.settings/.Settings"))

        if self.step("settings", 30, settings):
            time.sleep(4)
            self.swipes("settings scroll", "com.android.settings", 6, put)
        self.shell("input keyevent KEYCODE_HOME", 60 * self.slow)
        if self.install():
            for _ in range(pages):
                began, said = time.monotonic(), []

                def page(said=said):
                    said.append(self.ask("webview", 120 / self.slow))
                    return said[0]

                ok = self.step("webview", 120 / self.slow, page)
                if ok is None:
                    break
                hung = not ok or said[0][1].startswith(soak.STALLED)
                put("WebView page: hung", int(hung))
                if not hung:
                    put("WebView page: seconds to 30 frames", time.monotonic() - began)
        self.stop()
        self.start()
        put("second boot, s", self.boot_took)
        self.stop()


def run(a):
    if os.environ.get("GITHUB_ACTIONS") != "true":
        sys.exit("only on a runner")
    out, arms, end = Path(a.out), a.arms.split(), time.monotonic() + a.minutes * 60
    out.mkdir(parents=True, exist_ok=True)
    longest = 0
    for n in range(1, a.rounds + 1):
        began = time.monotonic()
        # Whole rounds only: an arm that is missing from one would be compared with another hour.
        if began + longest * 1.2 > end:
            print(f"no time for round {n}", flush=True)
            break
        for arm in arms if n % 2 else arms[::-1]:

            def put(what, value, arm=arm, n=n):
                with (out / "cost.jsonl").open("a") as f:
                    f.write(json.dumps({"round": n, "arm": arm, "what": what, "value": round(value, 2)}) + "\n")

            print(f"== round {n}, {arm}", flush=True)
            shape = {"image": a.image, "cores": a.cores, "memory": a.memory, "shard": n, "sleepers": None, "crash": False, "wait": 120, "looks": 0}
            emu = Path(a.emu)
            if ref := re.search(r"\+(ref\d)", arm):
                emu = emu.parent / ref[1] / emu.name
            args = argparse.Namespace(emu=str(emu), app=a.app, out=str(out / f"round-{n}" / arm), arm=arm, minutes=None, boots=1, tries=None, most=60, store="on", **shape)
            Path(args.out).mkdir(parents=True)
            one = Cost(args)
            try:
                one.measure(a.pages, put)
                put("rounds lost", 0)
            except (soak.Gone, soak.Late, soak.Wrong) as e:
                print(f"round {n} of {arm} is lost: {e}", flush=True)
                put("rounds lost", 1)
            finally:
                one.over.set()
                one.kill()
                avd = Path(os.environ["ANDROID_AVD_HOME"]) / f"{one.avd}.avd"
                shutil.rmtree(avd, ignore_errors=True)
                avd.with_suffix(".ini").unlink(missing_ok=True)
        longest = max(longest, time.monotonic() - began)
    return 0 if (out / "cost.jsonl").exists() else 1


def table(lines):
    """The figures of any number of jobs, as Markdown. Each line has a `job`, whose rounds are its own."""
    values, rounds = {}, {}
    for x in lines:
        values.setdefault((x["what"], x["arm"]), []).append(x["value"])
        rounds.setdefault((x["what"], x["arm"]), {}).setdefault((x["job"], x["round"]), []).append(x["value"])
    arms = list(dict.fromkeys(x["arm"] for x in lines))
    first = {what: n for n, what in enumerate(ORDER)}
    whats = sorted(dict.fromkeys(x["what"] for x in lines), key=lambda w: (first.get(w.partition(":")[0], len(ORDER)), w))
    pairs = [(a, b) for a in arms for b in arms if b.startswith(a + "+")]
    head = ["", *arms, *(f"`{b}` against `{a}`" for a, b in pairs)]
    out = [f"| {' | '.join(head)} |", "|" + "---|" * len(head)]
    for what in whats:
        cells = [what]
        for arm in arms:
            got = values.get((what, arm), [])
            if what.endswith("hung") or what == "rounds lost":
                cells.append(f"{sum(got):.0f} of {len(got)}")
            else:
                cells.append(f"{statistics.median(got):g} ({min(got):g} to {max(got):g}, {len(got)})" if got else "none")
        for a, b in pairs:
            one, other = rounds.get((what, a), {}), rounds.get((what, b), {})
            both = [(statistics.median(one[r]), statistics.median(other[r])) for r in one.keys() & other.keys()]
            changes = [100 * (y / x - 1) for x, y in both if x]
            counted = what.endswith("hung") or what == "rounds lost" or not changes
            higher = sum(c > 0 for c in changes)
            cells.append("" if counted else f"{statistics.median(changes):+.1f}% (higher in {higher} of {len(changes)} rounds)")
        out.append(f"| {' | '.join(cells)} |")
    return "\n".join(out)


def main():
    parse = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    of = parse.add_subparsers(dest="do", required=True)
    doing = of.add_parser("run")
    for name in ("emu", "app", "out", "arms"):
        doing.add_argument(f"--{name}", required=True)
    for name, default in (("rounds", 8), ("minutes", 320), ("pages", 5), ("cores", 4), ("memory", 2048)):
        doing.add_argument(f"--{name}", type=int, default=default)
    doing.add_argument("--image", default="36:default")
    of.add_parser("table").add_argument("dirs", nargs="+")
    a = parse.parse_args()
    if a.do == "run":
        return run(a)
    found = [(d, f) for d in a.dirs for f in Path(d).rglob("cost.jsonl")]
    lines = [json.loads(line) | {"job": d} for d, f in found for line in f.read_text().splitlines()]
    if not lines:
        sys.exit("no figures")
    print(f"## What the other build costs\n\nMedian (lowest to highest, how many); a change is the median of each round's own.\n\n{table(lines)}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
