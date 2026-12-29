#!/usr/bin/env python3
"""Whether a raw profile of a guest running `dd if=/dev/zero of=/dev/null` is right (#4825).

  python3 -I scripts/ci/x86-profile-check.py <profile.samples> <kallsyms>

Prints the hottest functions and one whole stack; exits 1 when the profile can't be true.
"""
import bisect
import collections
import sys


def symbols(path):
    rows = []
    for line in open(path):
        f = line.split()
        if len(f) >= 3 and f[1] in "tTwW":
            rows.append((int(f[0], 16), f[2]))
    rows.sort()
    if not rows or rows[-1][0] == 0:
        sys.exit("::error::kallsyms has no addresses: the guest shell isn't root")
    return [r[0] for r in rows], [r[1] for r in rows]


def main():
    lines = open(sys.argv[1]).read().splitlines()
    at = lines.index("samples")
    stats = dict(line.split(" ", 1) for line in lines[1:at])
    addresses, names = symbols(sys.argv[2])

    def name(pc):
        i = bisect.bisect_right(addresses, pc) - 1
        return names[i] if pc >> 47 and i >= 0 else "[user]"

    modes, stops, leaves = collections.Counter(), collections.Counter(), collections.Counter()
    copies = []
    for line in lines[at + 1:]:
        _, _, mode, stop, *pcs = line.split(" ")
        modes[mode] += 1
        if mode == "k":
            pcs = [int(p, 16) for p in pcs]
            # A return address is looked up at the call.
            stack = [name(pcs[0])] + [name(p - 1) for p in pcs[1:]]
            stops[stop] += 1
            leaves[stack[0]] += 1
            if any("read_iter_zero" in f or "read_zero" in f for f in stack):
                copies.append(stack)
    for key in ("rounds", "missed", "unreadable", "slowed", "dropped", "overhead", "per_sample_ns", "rate_hz"):
        print(f"{key} {stats[key]}")
    print(f"samples: {modes['k']} kernel, {modes['u']} user, {modes['i']} idle; kernel walks ended: {dict(stops)}")
    kernel = max(modes["k"], 1)
    for function, n in leaves.most_common(12):
        print(f"  {100 * n / kernel:5.1f}% {function}")
    entered = [s for s in copies if any(f.startswith(("entry_SYSCALL_64", "do_syscall_64")) for f in s)]
    print(f"stacks through /dev/zero's read: {len(copies)}, {len(entered)} of them from the system call's entry")
    if entered:
        print("one of them:")
        for f in max(entered, key=len):
            print(f"  {f}")

    rounds, vcpus = int(stats["rounds"]), int(stats["vcpus"])
    bad = []
    if rounds < 1000:
        bad.append(f"only {rounds} rounds in 5 s")
    if int(stats["unreadable"]) > rounds * vcpus * 0.02:
        bad.append(f"{stats['unreadable']} of {rounds * vcpus} reads had no answer")
    if len(copies) < rounds * 0.3:
        bad.append("dd's read is in too few stacks")
    if len(entered) < len(copies) * 0.9:
        bad.append("stacks don't reach the system call's entry")
    if modes["i"] < rounds:
        bad.append("no vCPU was idle")
    if bad:
        sys.exit("::error::" + "; ".join(bad))


main()
