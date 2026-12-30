#!/usr/bin/env python3
"""Fails when a registry dependency is built with different features by commands CI runs in turn.

Cargo keys a dependency's build on its feature set, and the set is unified over the packages and
targets one command selects. A dependency that one command builds with an extra feature (a
dev-dependency's `default`, a codec feature that turns on `num-traits/i128`) is built again, with
every crate above it, by the next command on the same target directory (#4293). This reads each
command's unit graph (`cargo --unit-graph`: no compiling, about a second each) and compares the
feature sets of every non-workspace unit across them.

  python3 scripts/check-feature-unification.py                   # run cargo for each command
  python3 scripts/check-feature-unification.py --compare A B...  # unit graphs already saved as JSON

The fix for a failure is to name the feature on a normal dependency of a workspace crate, so every
command enables it: see the `num-traits` and `regex-syntax` lines in crates/sim-core/Cargo.toml.
`--unit-graph` is a nightly flag; `RUSTC_BOOTSTRAP=1` lets the pinned stable toolchain take it.
"""

import json
import os
import subprocess
import sys

# The codec features the Linux job's second clippy and its tests turn on (.github/workflows/ci.yml).
CODECS = (
    "simee/openh264,simee/hevc,simee/vp8,simee/vp9,simee/av1,simee/aac,simee/opus,"
    "simee-emu/openh264,simee-emu/hevc,simee-emu/vp9,simee-emu/av1"
)

# The commands whose feature sets must agree, the first being what the others are compared to.
COMMANDS = [
    ("clippy --all-targets", ["check", "--workspace", "--all-targets"]),
    ("clippy --all-targets with the codec features", ["check", "--workspace", "--all-targets", "--features", CODECS]),
    ("doc (no dev-dependencies)", ["doc", "--workspace", "--no-deps"]),
]


def feature_sets(graph):
    """{(package, target kind): {sorted feature tuples}} for every unit that isn't a workspace path."""
    sets = {}
    for unit in graph["units"]:
        pkg = unit["pkg_id"]
        if "path+file" in pkg:
            continue
        name = pkg.split("#", 1)[-1]
        kind = unit["target"]["kind"][0]
        sets.setdefault((name, kind), set()).add(tuple(sorted(unit["features"])))
    return sets


def differences(base, other):
    """One line per unit both graphs build with different features."""
    lines = []
    for key in sorted(base.keys() & other.keys()):
        if base[key] == other[key]:
            continue
        a = {f for fs in base[key] for f in fs}
        b = {f for fs in other[key] for f in fs}
        lines.append(f"  {key[0]} ({key[1]}): first has {sorted(a - b)}, second has {sorted(b - a)}")
    return lines


def unit_graph(args):
    env = dict(os.environ, RUSTC_BOOTSTRAP="1")
    out = subprocess.run(
        ["cargo", *args, "--locked", "-Zunstable-options", "--unit-graph"],
        check=True, capture_output=True, text=True, env=env,
    )
    return json.loads(out.stdout)


def main(argv):
    if argv and argv[0] == "--compare":
        names = argv[1:]
        graphs = [json.load(open(p)) for p in names]
    else:
        names = [n for n, _ in COMMANDS]
        graphs = [unit_graph(a) for _, a in COMMANDS]
    sets = [feature_sets(g) for g in graphs]
    bad = 0
    for name, other in zip(names[1:], sets[1:]):
        lines = differences(sets[0], other)
        if lines:
            bad += len(lines)
            print(f"{names[0]} vs {name}: {len(lines)} dependency units built with other features:")
            print("\n".join(lines))
    if bad:
        print(
            "\nA command that follows another on one target directory rebuilds these units and every crate above them.\n"
            "Enable the feature on a normal dependency of a workspace crate so every command agrees "
            "(crates/sim-core/Cargo.toml has the pattern; docs/build.md \"Feature unification\").",
            file=sys.stderr,
        )
        return 1
    print(f"feature unification: {len(names)} commands agree on every dependency's features")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
