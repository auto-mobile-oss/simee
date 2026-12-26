"""TEMPORARY: why blocks are translated again. again.py <blocks> <emu's log>"""
import re
import sys
from collections import Counter, defaultdict

import numpy as np

MADE, RACED, CHANGED, FULL, EVICTED, WRITTEN, EMPTIED = range(7)
NAMES = ["made", "raced", "changed meanwhile", "no room", "evicted", "written", "emptied"]
SHARED, CPL = 1 << 13, None

raw = open(sys.argv[1], "rb").read()
log = open(sys.argv[2], errors="replace").read() if len(sys.argv) > 2 else ""
r = np.frombuffer(raw[: len(raw) // 80 * 80], dtype="<u8").reshape(-1, 10)
del raw
now, pc, place, h, first = (r[:, i].tolist() for i in range(5))
ids, at = (r[:, 5] & 0xFFFFFFFF).tolist(), (r[:, 5] >> 32).tolist()
length, slen, kind, cpu = (r[:, 6] & 0xFFFFFFFF).tolist(), (r[:, 6] >> 32 & 0xFFFF).tolist(), (r[:, 6] >> 48 & 0xFF).tolist(), (r[:, 6] >> 56).tolist()
took, spent, generated = r[:, 7], r[:, 8], r[:, 9]
kinds = Counter(kind)
made = r[(r[:, 6] >> 48 & 0xFF) == MADE]
M = len(made)
print("records:", {NAMES[k]: n for k, n in sorted(kinds.items())})
print(f"generator runs {int(generated.max()):,}; {int(spent.max()) / 1e9:.2f} s of vCPU time in translations, {spent.max() / M / 1000:.2f} us a block made")
print(f"time to publish, us: mean {made[:, 7].mean() / 1000:.2f}, median {np.median(made[:, 7]) / 1000:.2f}, 99% {np.percentile(made[:, 7], 99) / 1000:.1f}; over 100 us: {(made[:, 7] > 100000).sum():,}, together {made[:, 7][made[:, 7] > 100000].sum() / 1e9:.2f} s")
print(f"code bytes a block {(made[:, 6] & 0xFFFFFFFF).mean():.0f}, guest bytes {(made[:, 6] >> 32 & 0xFFFF).mean():.1f}; made in all {(made[:, 6] & 0xFFFFFFFF).sum() / 2**20:.0f} MiB")
print("span of the log, s:", (now[-1] - now[0]) / 1e9)
for line in re.findall(r"(?m)^.*(?:boot completed in|vcpu\d+ Counters).*$", log):
    print("  " + line[:1500])


def cpl(p):
    return p >> 2 & 3


def who(p):
    return "shared" if p & SHARED else "user" if cpl(p) == 3 else "kernel"


# 1. Why each was made.
places, contents, known = set(), set(), set()  # physical; bytes at an offset in a page; physical with bytes
last = {}  # key and bytes: how it went last
gone = {}  # physical and bytes: how its last form went, and when
living = defaultdict(set)  # physical and bytes: the keys that have a block now
of = {}  # id: what it is
why, by_who, age, twins = Counter(), Counter(), [], Counter()
minutes = defaultdict(Counter)
modes = Counter()
writers = Counter()
for i in range(len(kind)):
    k = kind[i]
    if k == MADE:
        p, a = place[i], pc[i]
        phys = p >> 24 << 12 | a & 4095
        what = (phys, h[i], slen[i])
        key = (a, p)
        content = (h[i], a & 4095, slen[i])
        alive = living[what]
        if phys not in places:
            reason = "new place, bytes seen in another page of RAM" if content in contents else "new place, new bytes"
        elif what not in known:
            reason = "other bytes at the place, seen in another page" if content in contents else "other bytes at the place"
        elif (key, h[i]) in last:
            how, when = last[key, h[i]]
            reason = f"same key: {how}"
            if how == "evicted":
                age.append(now[i] - when)
            if alive:
                twins[how] += 1
        elif alive:
            # The nearest living form.
            def differs(o):
                va, mode, form = (o[0] ^ a) >> 12 != 0, (o[1] ^ p) & ~SHARED & 0xFFFFFF, (o[1] ^ p) & SHARED
                if form:
                    return "own beside a shared one" if not p & SHARED else "shared beside an own one"
                return "another address and mode" if va and mode else "another address" if va else "another mode"
            order = ["another mode", "own beside a shared one", "shared beside an own one", "another address", "another address and mode"]
            reason = "a form lives: " + min((differs(o) for o in alive), key=order.index)
            if "mode" in reason:
                modes[min((o[1] ^ p) & 0xFFFFFF for o in alive)] += 1
        else:
            reason = f"new key, last form {gone.get(what, ('?', 0))[0]}"
        why[reason] += 1
        by_who[reason, who(p)] += 1
        minutes[(now[i] - now[0]) // 5_000_000_000][reason] += 1
        places.add(phys)
        contents.add(content)
        known.add(what)
        alive.add(key)
        of[ids[i]] = (key, what)
    elif k in (EVICTED, WRITTEN):
        got = of.pop(ids[i], None)
        if got is None:
            continue
        key, what = got
        how = "evicted" if k == EVICTED else "written"
        if k == WRITTEN:
            writers["another thread" if cpu[i] == 255 else "a vCPU"] += 1
        living[what].discard(key)
        last[key, what[1]] = (how, now[i])
        gone[what] = (how, now[i])
print(f"\nmade {M:,}; distinct physical places {len(places):,}; places with their bytes {len(known):,}; bytes at an offset {len(contents):,}; keys with bytes {len({(a, b, c) for a, b, c in zip(*(made[:, j].tolist() for j in (1, 2, 3)))}):,}")
for reason, n in why.most_common():
    print(f"{n:>10,} {100 * n / M:5.1f}%  {reason:50} " + ", ".join(f"{w} {by_who[reason, w]:,}" for w in ("kernel", "user", "shared") if by_who[reason, w]))
print("removed by a store, whose:", dict(writers))
print("same key again although another form lived:", dict(twins))
print("mode bits that differ:", {hex(m): n for m, n in modes.most_common(12)})
if age:
    a = np.array(age) / 1e9
    print("evicted and needed again after, s:", {q: round(float(np.percentile(a, q)), 2) for q in (10, 25, 50, 75, 90)})
print("\nevery 5 s: made, of them first, again after an eviction")
for t in sorted(minutes):
    m = minutes[t]
    print(f"{5 * t:>5} s {sum(m.values()):>9,} {sum(n for w, n in m.items() if w.startswith('new place')):>9,} {sum(n for w, n in m.items() if 'evicted' in w):>9,}")

# 2. The same requests with other caches: regions in a ring, the oldest retired at 2 blocks for each new one from when the newest is half full.
rows = list(zip(*(made[:, j].tolist() for j in (1, 2, 3)), (made[:, 6] & 0xFFFFFFFF).tolist(), (made[:, 6] >> 32 & 0xFFFF).tolist(), made[:, 7].tolist()))


def replay(mib, name, regions=16):
    size = (mib << 20) // regions
    held = [[] for _ in range(regions)]
    has, cur, used, cleared, misses, ns = {}, 0, 0, 0, 0, 0
    full = False
    for n, (a, p, b, l, s, t) in enumerate(rows):
        key = name(a, p, b, s)
        if key in has and has[key][0] == b:
            continue
        misses += 1
        ns += min(t, 100_000)
        l = (l + 15) & ~15
        if used + l > size:
            cur, used = (cur + 1) % regions, 0
            full = full or cur == regions - 1
            for j in held[cur][cleared:]:
                if has.get(j[0], (0, 0))[1] == j[1]:
                    del has[j[0]]
            held[cur], cleared = [], 0
        has[key] = (b, n)
        held[cur].append((key, n))
        used += l
        if full and used > size // 2:
            old = held[(cur + 1) % regions]
            for j in old[cleared : cleared + 2]:
                if has.get(j[0], (0, 0))[1] == j[1]:
                    del has[j[0]]
            cleared = min(cleared + 2, len(old))
    return misses, ns / 1e9


key = lambda a, p, b, s: (a, p)
names = {
    "as it is": key,
    "one for all addresses": lambda a, p, b, s: (a & 4095, p & ~SHARED),
    "one for all addresses and modes of its CPL": lambda a, p, b, s: (a & 4095, p >> 24, cpl(p)),
    "one for the same bytes in any page of RAM, same address": lambda a, p, b, s: (a, p & 0xFFFFFF, b, s),
    "one for the same bytes anywhere": lambda a, p, b, s: (a & 4095, cpl(p), b, s),
}
print("\nthe same requests in other caches: translations, and s of vCPU time to publish them (each at most 100 us)")
for what, f in names.items():
    for mib in (256, 384, 512, 768, 1024, 4000):
        n, s = replay(mib, f)
        print(f"{mib:>5} MiB {what:56} {n:>10,} {s:7.2f} s", flush=True)
n, s = replay(256, key, 64)
print(f"  256 MiB in 64 regions {'':46} {n:>10,} {s:7.2f} s")
