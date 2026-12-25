#!/usr/bin/env python3
"""Tries every order of steps by which a CPU could run stale code of the x86-64 translator, in a small form of its protocol.

One vCPU runs, on two host CPUs, against a fixed list of another's steps that may come at any time. `src/x86serialize.rs` tests the same
rules on the real block cache with more of everything, at random; this finds the shortest way there: most bugs in
seconds, and all of it in about ten minutes.

A host CPU may have any code from since it last serialized. A thread that slept wakes on any CPU without serializing it (SYSRET); one that
was interrupted has it serialized (IRET). `amd` makes links at once: who sees a new link sees the code stored before it (AMD APM volume 2,
7.6.1). `intel` has every CPU serialize first. A signal handler's return is a system call, and is taken not to serialize.

    python3 tear/x86-serialize.py            the protocol has to be clean, and each planted bug found
    python3 tear/x86-serialize.py --trace    with the steps to each bug
"""

import sys
from collections import deque

CPUS = (0, 1)
OLD = "O"


def publish(b, place, amd, bugs):
    """What `Host::write` and the table do. `count` is `CodeMemory::stored`, looked at before a vCPU serializes."""
    code, count, table = ("code", b, place), ("count", b), ("table", b)
    if "fresh-is-exempt" in bugs:
        return [code, table]
    return [count, code, table] if "count-before-code" in bugs else [code, count, table]


def barrier(bugs):
    hits = [("hit", c) for c in CPUS]
    return [*hits, ("raise",)] if "barrier-counted-late" in bugs else [("raise",), *hits]


def link(a, b, amd, bugs):
    return [("link", a, b)] if amd else [*barrier(bugs), ("link", a, b)]


def forget(blocks, links):
    """Out of the table, the links to them taken back, every vCPU told, and then no vCPU may still be there (`Removed::start`).
    After that there is room for other code (`Cache::evict`), while they run."""
    return [*[("drop", b) for b in blocks], *[("link", a, None) for a in links], ("order",), ("wait",)]


def programs(amd, bugs):
    def new(b, place):
        return publish(b, place, amd, bugs)

    def to(a, b):
        return link(a, b, amd, bugs)

    n, m = new("N", 1), new("M", 2)
    yield "one block", n + to(OLD, "N")
    yield "M, then N, and N to M", m + n + to(OLD, "N") + to("N", "M")
    yield "N, then M, and N to M", n + to(OLD, "N") + m + to("N", "M")
    yield "N to M is first", n + m + to("N", "M") + to(OLD, "N")
    yield "a region written again", n + to(OLD, "N") + forget("N", OLD) + new("P", 1) + to(OLD, "P")
    yield "an order after another", n + to(OLD, "N") + [("order",)] + forget("N", OLD)
    # `Cache::retire` waits for nobody, so who is in N may stay. The cache takes back a dead block's exit like any other.
    dead_exit = [] if "dead-exit-kept" in bugs else ["N"]
    yield "a dead block's exit", n + m + to("N", "M") + [("drop", "N"), ("order",)] + forget("M", dead_exit)
    yield "a region written again, no link", n + forget("N", "") + new("P", 1)
    swapped = new("P", 2) + new("Q", 1) + to(OLD, "P") + to("P", "Q")
    yield "two written again, swapped", n + m + to(OLD, "N") + to("N", "M") + forget("NM", [OLD, "N"]) + swapped
    if "link-too-new" in bugs:
        yield "a block from after the barrier", barrier(bugs) + n + [("link", OLD, "N")]


class World:
    """What the other vCPU's first `t` steps have made."""

    def __init__(self, steps):
        self.steps = steps
        self.stored_at = {OLD: 0} | {s[1]: t + 1 for t, s in enumerate(steps) if s[0] == "code"}
        self.place = {OLD: 0} | {s[1]: s[2] for s in steps if s[0] == "code"}
        self.count, self.raised, self.table, self.here, self.links = [1], [0], [frozenset(OLD)], [{0: OLD}], [{}]
        for s in steps:
            self.count.append(self.count[-1] + (s[0] == "count"))
            self.raised.append(self.raised[-1] + (s[0] == "raise"))
            table = self.table[-1]
            self.table.append(table | {s[1]} if s[0] == "table" else table - {s[1]} if s[0] == "drop" else table)
            self.here.append(self.here[-1] | {s[2]: s[1]} if s[0] == "code" else self.here[-1])
            self.links.append(self.links[-1] | {s[1]: s[2]} if s[0] == "link" else self.links[-1])
        counted = [OLD, *[s[1] for s in steps if s[0] == "count"]]
        # From when on nobody may get to a block that was dropped.
        waits = [t + 1 for t, s in enumerate(steps) if s[0] == "wait"]
        self.over = {s[1]: next(x for x in waits if x > t) for t, s in enumerate(steps) if s[0] == "drop"}
        # What a serialize at step t is good for: only new code and links make one differ from the last.
        self.good = [0]
        for t, s in enumerate(steps):
            self.good.append(t + 1 if s[0] in ("code", "link") else self.good[-1])
        self.number = {b: counted.index(b) if b in counted else -1 for b in self.stored_at}


# Outside translated code, where a system call may be; between the test's steps and in the code none is.
OUTSIDE = ("away", "in", "found", "obey", "took")


def search(steps, amd, bugs):
    """The shortest way to stale code, or None, and how many states there are."""
    w = World(steps)
    # t: the other's steps so far. ser: when each CPU last serialized. shown: (CPU, block) that a link has shown it. on: a CPU, or
    # I (interrupted) or S (asleep, which is worse, so where it may sleep nothing interrupts it). pc. cur: the block it is in, or goes to. mark: the last serialize's (blocks, barriers, CPU,
    # wanted). regs: the test's (barriers, CPU, blocks). jump, back: a block in the jump cache and one on the return stack. told: an order to forget
    # waits. rest: it can't be in anything that was dropped before the last order. forgot: it took an order since it was last out of the code.
    start = (0, (0, 0), frozenset(), 0, "away", None, (0, 0, None, True), (0, None, 0), None, None, False, True, False)
    names = ("t", "ser", "shown", "on", "pc", "cur", "mark", "regs", "jump", "back", "told", "rest", "forgot")
    came, todo = {start: None}, deque([start])

    def nexts(s):
        t, ser, shown, on, pc, cur, mark, regs, jump, back, told, rest, forgot = s

        def to(**k):
            return tuple(k[n] if n in k else v for n, v in zip(names, s, strict=True))

        def fresh(c):
            return {"ser": tuple(w.good[t] if i == c else x for i, x in enumerate(ser)), "shown": frozenset(x for x in shown if x[0] != c)}

        def arrive(b, by_link=False, pc="code", **k):
            """The CPU fetches `b`: whether it may be there still, and what it gets is `b` now. Behind a call that returned it may be
            forgotten: no guest code is there, only a comparison and the block's exit."""
            c = k.get("on", on)
            if (pc == "code" and t >= w.over.get(b, t + 1)) or w.here[t].get(w.place[b]) != b:
                return None
            if ser[c] >= w.stored_at[b] or (c, b) in shown:
                return to(pc=pc, cur=b, **k)
            if amd and by_link:
                return to(pc=pc, cur=b, shown=shown | {(c, b)}, **k)
            return None

        if t < len(steps):
            step = steps[t]
            name = "other: " + " ".join(map(str, step))
            if step[0] == "order":
                yield name, to(t=t + 1, told="jumps" if "evict-keeps-returns" in bugs else "all", rest=pc == "away")
            elif step[0] == "hit" and on == step[1]:
                yield name, to(t=t + 1, ser=tuple(w.good[t] if i == on else x for i, x in enumerate(ser)), shown=fresh(on)["shown"])
            elif step[0] != "wait" or rest:
                yield name, to(t=t + 1)

        if on == "I":
            for c in CPUS:
                yield f"goes on, on CPU {c}", to(on=c, **fresh(c))
            return
        if on == "S":
            for c in CPUS:
                yield f"wakes on CPU {c}", to(on=c)
            return
        # The number of the CPU is the last thing that the test reads before "enter".
        by_call = pc == "enter" and "cpu-read-by-call" in bugs
        asleep = pc in OUTSIDE or by_call or (pc == "out" and "leave-test-late" in bugs)
        yield ("sleeps", to(on="S")) if asleep else ("is interrupted", to(on="I"))

        wanted = (0, 0, None, True)
        if pc == "away":
            yield "comes in", to(pc="in", cur=None)
        elif pc == "in":
            for b in w.table[t]:
                m = wanted if w.number[b] >= mark[0] else mark
                if "fresh-is-exempt" in bugs and w.number[b] < 0:
                    m = mark
                yield f"finds {b}", to(pc="found", cur=b, mark=m)
                yield f"finds {b}, and keeps it for jumps", to(pc="found", cur=b, mark=m, jump=b)
            if cur:
                yield f"wants to go back to {cur}", to(pc="found")
            # `Grace`: it is in no block that it doesn't look up again.
            yield "goes away", to(pc="away", cur=None, rest=True)
        elif pc == "found":
            if "obey-before-order" in bugs and told:
                yield "sees an order, serializes", to(pc="obey", **fresh(on))
            else:
                yield "looks for orders", to(pc="obey")
        elif pc == "obey":
            if told:
                every = told == "all"
                yield "takes the order", to(pc="took", told=False, jump=None, back=None if every else back, forgot=every)
            else:
                yield "has no order", to(pc="test")
        elif pc == "took":
            keep = "forget-unserialized" in bugs or "obey-before-order" in bugs
            yield f"goes on to {cur}", to(pc="test", mark=mark if keep else wanted)
        elif pc == "test":
            yield "loads the barriers", to(pc="look", regs=(w.raised[t], None, 0))
        elif pc == "look":
            moved = mark[2] != on and "no-cpu-test" not in bugs
            if mark[3] or mark[1] != regs[0] or moved:
                yield "has a reason, loads the blocks", to(pc="serialize", regs=(regs[0], on, w.count[t]))
            else:
                yield "has no reason", to(pc="enter")
        elif pc == "serialize":
            late = "serialize-before-count" in bugs
            yield "serializes", to(pc="count" if late else "note", **fresh(on))
        elif pc == "count":
            yield "loads the blocks", to(pc="note", regs=(regs[0], regs[1], w.count[t]))
        elif pc == "note":
            cpu = regs[1] if "cpu-before-serialize" in bugs else on
            yield "notes it", to(pc="enter", mark=(regs[2], regs[0], cpu, False))
        elif pc == "enter":
            yield f"enters {cur}", arrive(cur, regs=(0, None, 0))
        elif pc in ("code", "behind"):
            # The displacement as it is now, or as this CPU may still have it.
            now = w.links[t].get(cur)
            for b in {w.links[i].get(cur) for i in range(ser[on], t + 1)} - {None}:
                # The rule is for the store that shows the block: any value the CPU sees is one, and comes with what was stored before.
                yield f"follows {'the' if b == now else 'an old'} link to {b}", arrive(b, True)
            if back:
                yield f"returns to {back}", arrive(back, pc="behind")
            if jump and not told:
                yield f"jumps to {jump}", arrive(jump)
            if pc == "behind":
                yield "leaves", to(pc="out", cur=None)
                return
            yield "calls", to(back=cur)
            yield "leaves", to(pc="out")
            # The handler sends it to `landing`, which is not in the code cache. Its return is a system call, so it may be on the CPU
            # of the mark again, and not on the one where a link showed it a block: this has to want a serialize by itself.
            for c in CPUS:
                yield f"faults, and lands on CPU {c}", to(pc="out", on=c, mark=mark if "fault-unnoted" in bugs else wanted)
                if "handler-goes-back" in bugs:
                    yield f"faults, and is back in {cur} on CPU {c}", arrive(cur, on=c)
        elif pc == "out":
            note = mark[2] != on and "moved-unnoted" not in bugs
            # It may have gone on in a forgotten block after the order, and called there. Nor may it go back into that.
            put = back if not forgot or "returns-emptied-once" in bugs else None
            stay = cur if not forgot or "resumes-after-order" in bugs else None
            yield "is out", to(pc="in", mark=wanted if note else mark, back=put, cur=stay, forgot=False)

    while todo:
        s = todo.popleft()
        for name, n in nexts(s):
            if n is None:
                way = [name]
                while came[s]:
                    s, name = came[s]
                    way.append(name)
                return way[::-1], len(came)
            if n not in came:
                came[n] = (s, name)
                todo.append(n)
    return None, len(came)


BOTH = ("amd", "intel")
# Each bug, and the hosts it does harm on.
BUGS = {
    "count-before-code": BOTH,
    "serialize-before-count": BOTH,
    "no-cpu-test": BOTH,
    "cpu-read-by-call": BOTH,
    "forget-unserialized": BOTH,
    "obey-before-order": BOTH,
    "fresh-is-exempt": BOTH,
    "handler-goes-back": BOTH,
    # With the return stack emptied on the way out too, nobody comes back to a dead block after its order, so its exit does no harm.
    "dead-exit-kept": (),
    "evict-keeps-returns": BOTH,
    "returns-emptied-once": BOTH,
    "resumes-after-order": BOTH,
    "moved-unnoted": ("amd",),
    "fault-unnoted": ("amd",),
    "leave-test-late": ("amd",),
    "barrier-counted-late": ("intel",),
    "link-too-new": ("intel",),
    # With the test on leaving, no order of these two does harm. Without it, it does on both.
    "cpu-before-serialize": (),
    "cpu-before-serialize moved-unnoted": BOTH,
}


def main():
    trace, wrong = "--trace" in sys.argv[1:], 0
    for host in BOTH:
        for bugs in ("", *BUGS):
            found, states, where = None, 0, ""
            for name, steps in programs(host == "amd", bugs.split()):
                if found:
                    break
                way, n = search(steps, host == "amd", bugs.split())
                states += n
                found, where = way, name
            due = bool(bugs) and host in BUGS[bugs]
            wrong += due != bool(found)
            verdict = f"stale code in {len(found)} steps ({where})" if found else "clean"
            print(f"{'ok   ' if due == bool(found) else 'WRONG'} {host:5} {bugs or 'as it is':36} {verdict}, {states} states", flush=True)
            if found and (trace or not due):
                print("".join(f"        {i + 1:2} {step}\n" for i, step in enumerate(found)), end="", flush=True)
    return 1 if wrong else 0


if __name__ == "__main__":
    sys.exit(main())
