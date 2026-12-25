"""TEMPORARY: makes work/x86-bench-smp's boot benchmark do two more things, for boots.sh.

  boots.py bench <tree>       of the benchmark: each arm one more boot of a build that times the cache's lock by who holds it, and the
                              table has the parts of the vCPUs' time. The benchmark stretches every arm's timeouts already.
"""
import sys
from pathlib import Path

tree = Path(sys.argv[2])


def change(path, *pairs):
    text = (tree / path).read_text()
    for old, new in pairs:
        if text.count(old) != 1:
            sys.exit(f"{path}: {text.count(old)} places for {old!r}")
        text = text.replace(old, new)
    (tree / path).write_text(text)


change(
    ".github/workflows/x86-bench.yml",
    ("      max-parallel: 3\n", "      max-parallel: 2\n"),
    (
        "          cp ../target/dist/emu ../bin/timed\n",
        "          cp ../target/dist/emu ../bin/timed\n"
        "          python3 -I ../.github/x86-lock2/holds.py . emu\n"
        "          cargo build --locked --profile dist -p simee-emu\n"
        "          cp ../target/dist/emu ../bin/held\n",
    ),
)
change(
    ".github/x86-bench.py",
    ("        profiles, counted, waits = {}, {}, {}\n", """        profiles, counted, waits = {}, {}, {}
        self.held = {}
        for arm in names:
            self.restore()
            self.held[arm] = self.boot(f"{arm}-held", arm, until, kind="held")[1]
"""),
    ("        if counted:\n", """        parts = {a: Counter() for a in names}
        for a in names:
            for body in re.findall(r"vcpu\\d+ Counters \\{(.*?)\\}", logs[a]):
                for ms, part, n in re.findall(r"([\\d.]+) (\\w+) \\((\\d+)\\)", body):
                    parts[a][part] += float(ms) / 1000
                    parts[a][part + " times"] += int(n)
        for part in dict.fromkeys(p for c in parts.values() for p in c if not p.endswith(" times")):
            row(f"last timed boot, s of all vCPUs: {part}", lambda a, part=part: f"{parts[a][part]:.2f} ({parts[a][part + ' times']} times)", names)
        if counted:
"""),
    ("        for a in names:\n            lines = re.findall(", """        for a in names:
            text += ["", f"The cache's lock in a boot of {a} that times it:", "", "```", *re.findall(r"(?m)^holds: .*", self.held[a]), "```"]
        for a in names:
            lines = re.findall("""),
)
