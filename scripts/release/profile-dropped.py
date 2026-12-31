#!/usr/bin/env python3
"""How much of a profile the compiler couldn't use. Fails above $LIMIT percent.

  profile-dropped.py <llvm-profdata show --all-functions --counts> <cargo's --message-format=json>

$PROFILE_DROPPED_CRATE names the crate that must have run in the profile (default: the x86 translator's, `simee_emu_x86gen`;
`pgo-arm.sh` sets the arm64 interpreter's).

The compiler warns of two things (`-pgo-warn-missing-function`, `-no-pgo-warn-mismatch-comdat-weak=false`):

- "function control flow change detected (hash mismatch)": the function isn't the one that was counted. Its counts are lost.
- "no profile data available for function": nothing under its name. On macOS mostly functions that aren't in `emu`, whose counters
  the linker dropped with them (6,690 in a build whose profile fits; none on Linux), and that is nothing lost. But a function that ran and now has another name
  is: Rust's names have a hash of their crate's settings, and other features give every function another name. So such a function is
  looked for without those hashes.

Of a small function many crates have a copy of their own, which the profile keeps apart as `<crate>.<hash>-cgu.0;<name>`. The warning
begins with that module.

What counts is the share of all counts that was lost, not the number of functions: 1 in 11 functions runs in a boot at all.
"""

import json
import os
import re
import sys

# Measured: a build with a profile of the same commit, settings and host loses 0.00%. With a profile whose names have other hashes for three
# of the translator's crates it lost 48%, and 28% with another cargo profile as well. If the gain shrinks with the share, 5% is about 0.1 s
# of the 2 s that the profile takes off a boot with 4 vCPUs.
LIMIT = 5.0

WARNED = re.compile(r"(?:(\S+): )?.*(hash mismatch|no profile data available for function)\)? (\S+) Hash = ")


def plain(name):
    """The name without the hashes of the module and the crates in it."""
    module, semicolon, function = name.rpartition(";")
    return module.partition(".")[0] + semicolon + re.sub(r"Cs[0-9A-Za-z]*_", "C_", function)


def counts(text):
    """By name, how often its blocks ran together."""
    found, name = {}, None
    for line in text:
        if m := re.match(r"  (\S.*):$", line):
            name = m[1]
        elif m := re.match(r"\s+Block counts: \[(.*)\]", line):
            found[name] = found.get(name, 0) + sum(int(n) for n in m[1].split(",") if n.strip().isdigit())
    return found


def warned(messages):
    """The functions that changed, and those without counts: (module, name)."""
    changed, missing = set(), set()
    for line in messages:
        if '"compiler-message"' not in line:
            continue
        if m := WARNED.match(json.loads(line)["message"]["message"]):
            (changed if m[2] == "hash mismatch" else missing).add((m[1] or "", m[3].rpartition(";")[2]))
    return changed, missing


def lost(ran, changed, missing):
    """What ran and the compiler didn't use, with its counts."""
    names = {name for module, function in changed for name in (function, f"{module};{function}")}
    # With this very name in the profile, but for no module, the warning is about one crate's own copy of it.
    renamed = {plain(f"{module};{function}") for module, function in missing}
    renamed |= {plain(function) for _, function in missing if function not in ran}
    return {name: n for name, n in ran.items() if n and (name in names or plain(name) in renamed)}


def main(profile, messages):
    with open(profile, encoding="utf-8", errors="replace") as f:
        ran = counts(f)
    with open(messages, encoding="utf-8", errors="replace") as f:
        changed, missing = warned(f)
    total = sum(ran.values())
    if not total:
        sys.exit("profile-dropped: nothing ran in this profile")
    ran_crate = os.environ.get("PROFILE_DROPPED_CRATE", "simee_emu_x86gen")
    if not any(ran_crate in name and n for name, n in ran.items()):
        sys.exit(f"profile-dropped: {ran_crate} didn't run in this profile")
    gone = lost(ran, changed, missing)
    percent = 100 * sum(gone.values()) / total
    print(
        f"profile-dropped: {percent:.2f}% of the counts lost, in {len(gone)} of the {sum(1 for n in ran.values() if n)} functions that ran; "
        f"{len(changed)} functions changed, {len(missing)} without counts"
    )
    for name, n in sorted(gone.items(), key=lambda of: -of[1])[:10]:
        print(f"  {100 * n / total:6.2f}%  {name[:200]}")
    if percent > LIMIT:
        sys.exit(f"profile-dropped: more than {LIMIT}%: was `emu` built with other features, another toolchain or other code than the profile's?")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    main(*sys.argv[1:])
