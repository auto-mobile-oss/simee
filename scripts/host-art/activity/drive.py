#!/usr/bin/env python3
"""Does the same steps on host ART and on a device, and compares what `observe` would read.

  drive.py host OUT STEPS -- run.sh ARG...      the process behind run.sh ... --serve
  drive.py device OUT STEPS -- adb -s SERIAL    a booted device with the app in front
  drive.py compare HOST_OUT DEVICE_OUT          texts and sizes, step by step
"""
import json, os, re, statistics, subprocess, sys, time
import xml.etree.ElementTree as ET


def nodes(xml):
    out = []
    for n in ET.fromstring(xml).iter("node"):
        name = n.get("text") or n.get("content-desc")
        x1, y1, x2, y2 = map(int, re.findall(r"-?\d+", n.get("bounds")))
        if name:
            out.append((name, x1, y1, x2, y2))
    return out


class Host:
    def __init__(self, command, log):
        self.p = subprocess.Popen(command + ["--serve"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(log, "w"), text=True)
        for line in self.p.stdout:
            print(line.rstrip()[:200])
            if line.startswith("READY"):
                return
        sys.exit(f"host ART ended before it was ready; see {log}")

    def ask(self, line):
        self.p.stdin.write(line + "\n")
        self.p.stdin.flush()
        for answer in self.p.stdout:
            if answer.startswith("ANSWER "):
                a = json.loads(answer[7:])
                if not a["ok"]:
                    raise RuntimeError(a["error"])
                return a
            print(answer.rstrip()[:200])
        raise RuntimeError("the process ended")

    def step(self, line):
        self.ask(line)

    def observe(self):
        return self.ask("observe")["xml"]

    def screenshot(self, path):
        self.ask("screenshot " + os.path.abspath(path))

    def end(self):
        self.p.stdin.write("quit\n")
        self.p.stdin.close()
        self.p.wait(30)


class Device:
    def __init__(self, adb):
        self.adb = adb

    def run(self, *a):
        return subprocess.run(self.adb + list(a), capture_output=True, timeout=60).stdout

    def step(self, line):
        name, _, arg = line.partition(" ")
        if name in ("tap", "hold"):
            found = [n for n in nodes(self.observe()) if n[0].lower() == arg.lower()]
            if not found:
                raise RuntimeError(f'no "{arg}" to {name}')
            x, y = (found[0][1] + found[0][3]) // 2, (found[0][2] + found[0][4]) // 2
            self.run("shell", f"input tap {x} {y}" if name == "tap" else f"input swipe {x} {y} {x} {y} 700")
        elif name == "at":
            self.run("shell", "input tap " + arg.replace(",", " "))
        elif name == "swipe":
            self.run("shell", "input swipe " + arg.replace(",", " "))
        elif name == "text":
            self.run("shell", "input text " + arg)
        elif name == "back":
            self.run("shell", "input keyevent BACK")
        else:
            raise RuntimeError("no step " + name)
        time.sleep(1.5)

    def observe(self):
        for _ in range(5):
            out = self.run("exec-out", "uiautomator dump /dev/tty").decode(errors="replace")
            if "</hierarchy>" in out:
                return out[: out.index("</hierarchy>") + 12]
            time.sleep(1)
        raise RuntimeError("no dump: " + out[:200])

    def screenshot(self, path):
        open(path, "wb").write(self.run("exec-out", "screencap -p"))

    def end(self):
        pass


def drive(kind, out, steps, command):
    os.makedirs(out, exist_ok=True)
    d = Host(command, out + "/stderr.txt") if kind == "host" else Device(command)
    failed = 0
    for i, line in enumerate(["start"] + [s.strip() for s in open(steps) if s.strip() and not s.startswith("#")]):
        began = time.time()
        try:
            if line != "start":
                d.step(line)
            took = time.time() - began
            xml = d.observe()
            seen = time.time() - began - took
            open(f"{out}/{i:02}.xml", "w").write(xml)
            d.screenshot(f"{out}/{i:02}.png")
            if not os.path.getsize(f"{out}/{i:02}.png"):
                raise RuntimeError("an empty picture")
            print(f"{i:02} {line}: {took * 1000:.0f} ms, observe {seen * 1000:.0f} ms, {len(nodes(xml))} named nodes", flush=True)
        except Exception as e:  # noqa: BLE001: each step is reported, and any failure fails the run
            failed += 1
            print(f"{i:02} {line}: FAILED {e}", flush=True)
    d.end()
    open(out + "/steps.txt", "w").write(open(steps).read())
    sys.exit(1 if failed else 0)


def compare(host, device):
    steps = ["start"] + [s.strip() for s in open(host + "/steps.txt") if s.strip() and not s.startswith("#")]
    for i, line in enumerate(steps):
        try:
            h, d = (nodes(open(f"{o}/{i:02}.xml").read()) for o in (host, device))
        except OSError as e:
            print(f"{i:02} {line}: {e}")
            continue
        a, b = {n[0] for n in h}, {n[0] for n in d}
        # A name used once on both sides is the same node: is it as large, and how far is it moved?
        pairs = [(x, y) for x in h for y in d if x[0] == y[0] and sum(n[0] == x[0] for n in h) == 1 == sum(n[0] == x[0] for n in d)]
        size = [max(abs((x[3] - x[1]) - (y[3] - y[1])), abs((x[4] - x[2]) - (y[4] - y[2]))) for x, y in pairs]
        moved = [y[2] - x[2] for x, y in pairs]
        print(f"{i:02} {line}: {len(a & b)} names on both" + (f", {sum(s <= 2 for s in size)} of {len(size)} the same size, {statistics.median(moved):.0f} px lower on the device (median)" if pairs else ""))
        for what, only in (("only on host ART", a - b), ("only on the device", b - a)):
            if only:
                print(f"     {what}: {sorted(only)}")


if sys.argv[1] == "compare":
    compare(sys.argv[2], sys.argv[3])
else:
    drive(sys.argv[1], sys.argv[2], sys.argv[3], sys.argv[5:])
