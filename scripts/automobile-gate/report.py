#!/usr/bin/env python3
"""The gate log (scripts/automobile-gate.sh) grouped.

  report.py report <log>    the escaped calls for a person; exit 1 when there are any
  report.py by-tool <log>   TSV: step, call family, count, background (yes when the same family
                            also ran in the "(idle)" step, with no AutoMobile tool running)

Exit 2: a line that isn't JSON (a log nobody can vouch for is not a clean one).
"""

import json
import sys
from collections import Counter, defaultdict

IDLE = "(idle)"
# Options that take a value, so the word after them is not the subcommand.
VALUED = {"-s", "-H", "-P", "-L", "-t", "-sdk", "--sdk", "-toolchain", "--toolchain", "--set"}
# Shell words that take the interesting one as their first argument.
WRAPPERS = {"cmd", "dumpsys", "settings", "pm", "am", "wm", "svc", "su", "content"}
EXAMPLES = 5


def words(argv):
    """argv without options and their values."""
    out, skip = [], False
    for a in argv:
        if skip:
            skip = False
        elif a in VALUED:
            skip = True
        elif not a.startswith("-"):
            out.append(a)
    return out


def subcommand(call):
    return (words(call.get("argv", [])) or [""])[0]


def family(call):
    """What a call asks for, short enough to group by: `adb shell dumpsys window`,
    `xcrun simctl spawn launchctl`."""
    tool, w = call.get("tool", "?"), words(call.get("argv", []))
    if tool == "adb" and w and w[0] in ("shell", "exec-out"):
        # The shell command may be one argument or several.
        shell = " ".join(w[1:]).split()
        keep = 2 if shell and shell[0] in WRAPPERS else 1
        return " ".join([tool, w[0], *shell[:keep]])
    if tool == "adb" and w[:1] == ["emu"]:
        # The console command: `emu avd name` is polling, `emu sensor set` is a tool's own.
        return " ".join([tool, *w[:2]])
    if tool == "adb" and w[:1] == ["forward"] and "--list" in call["argv"]:
        return "adb forward --list"
    if tool == "xcrun" and w[:2] == ["simctl", "spawn"]:
        return " ".join([tool, "simctl spawn", *[x.rsplit("/", 1)[-1] for x in w[3:4]]])
    if tool == "xcrun":
        # devicectl names its verb in several words, then paths.
        verb = [x for x in w if "/" not in x]
        return " ".join([tool, *verb[: 4 if w[:1] == ["devicectl"] else 2]])
    if tool == "xcodebuild":
        return " ".join([tool, *[x for x in w if x in ("test", "test-without-building", "build-for-testing")]])
    return " ".join([tool, *w[:1]])


def read(path):
    calls = []
    with open(path, encoding="utf-8", errors="replace") as f:
        for n, line in enumerate(f, 1):
            if not line.strip():
                continue
            try:
                calls.append(json.loads(line))
            except ValueError:
                print(f"gate: line {n} is not JSON: {line.strip()}", file=sys.stderr)
                sys.exit(2)
    return calls


def by_tool(calls):
    background = {family(c) for c in calls if c.get("step") == IDLE}
    counts, order = defaultdict(Counter), []
    for c in calls:
        step = c.get("step") or "(no step)"
        if step not in counts:
            order.append(step)
        counts[step][family(c)] += 1
    return [
        (step, fam, n, "yes" if fam in background else "no")
        for step in order
        for fam, n in counts[step].most_common()
    ]


def report(calls):
    if not calls:
        print("gate: clean, no escaped calls")
        return 0
    print(f"gate: {len(calls)} escaped call(s)")
    groups = defaultdict(list)
    for c in calls:
        groups[(c.get("tool", "?"), subcommand(c))].append(c)
    for (tool, sub), group in sorted(groups.items()):
        print(f"\n{tool} {sub}: {len(group)}")
        for c in group[:EXAMPLES]:
            print(f"  {' '.join(c.get('argv', []))}\n    cwd: {c.get('cwd')}\n    parent: {c.get('parent', '').strip()}")
        if len(group) > EXAMPLES:
            print(f"  ... {len(group) - EXAMPLES} more")
    if any(c.get("step") for c in calls):
        print("\nby AutoMobile tool (* also runs with no tool running):")
        last = None
        for step, fam, n, background in by_tool(calls):
            if step != last:
                print(f"  {step}")
                last = step
            print(f"    {n:4} {fam}{' *' if background == 'yes' else ''}")
    return 1


def main():
    if len(sys.argv) != 3 or sys.argv[1] not in ("report", "by-tool"):
        print(__doc__, file=sys.stderr)
        return 2
    calls = read(sys.argv[2])
    if sys.argv[1] == "report":
        return report(calls)
    for row in by_tool(calls):
        print("\t".join(str(x) for x in row))
    return 0


if __name__ == "__main__":
    sys.exit(main())
