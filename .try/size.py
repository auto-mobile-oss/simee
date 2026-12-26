"""TEMPORARY: what the code cache's bytes are for. size.py <file> [<emu's log>]"""
import re
import sys

import numpy as np

PARTS = "work address table fixed stack poll flags exit pad returned indirect sharedstart outer coldmiss coldpoll coldlanding coldother counting".split()
MORE = "len guest insns mode place exits points table_n fixed_n stack_n covered cold_at outer_at saved_n tcov tahead tgroups scov sahead sgroups restored recomputed".split()
W = len(PARTS) + len(MORE)
f = open(sys.argv[1], "rb")
n, p = np.fromfile(f, "<u8", 2).tolist()
runs = np.fromfile(f, "<u8", n).astype(float)
w = np.fromfile(f, "<u4", n * W).reshape(n, W)
paths = np.fromfile(f, "u1", p)
saves = np.fromfile(f, "<u8")
all_runs = runs
ok = w[:, len(PARTS)] > 0
runs, w = runs[ok], w[ok].astype(np.int64)
c = {name: w[:, i] for i, name in enumerate(PARTS + MORE)}
n = len(runs)
mine = c["len"] - c["counting"]
print(f"{n:,} blocks, {runs.sum() / 1e9:.3f} billion runs")
print("sum of the parts is the length:", bool((w[:, : len(PARTS)].sum(1) == c["len"]).all()))
print(f"bytes a block without this count's own {mine.mean():.1f}, up to a multiple of 16 {((mine + 15) // 16 * 16).mean():.1f}; guest bytes {c['guest'].mean():.1f}, instructions {c['insns'].mean():.2f}, exits {c['exits'].mean():.2f}, points {c['points'].mean():.2f}")
R = runs.sum()
mode = c["mode"]
shared = (mode >> 13 & 1) == 1
kernel = (mode >> 2 & 3) != 3
classes = {"all": np.ones(n, bool), "kernel": kernel, "user": ~kernel & ~shared, "shared": shared}
print("\nbytes a block, each made once, and % of all")
print(f"{'':12}" + "".join(f"{k:>16}" for k in classes) + "   by runs: all, kernel, user, shared")
for name in PARTS[:-1]:
    line = f"{name:12}"
    for m in classes.values():
        line += f"{c[name][m].mean():8.1f} {100 * c[name][m].sum() / mine[m].sum():6.1f}%"
    line += "  " + "".join(f"{(c[name][m] * runs[m]).sum() / max(1, runs[m].sum()):8.1f}" for m in classes.values())
    print(line)
print(f"{'blocks':12}" + "".join(f"{m.sum():16,}" for m in classes.values()) + "  " + "".join(f"{runs[m].sum() / 1e9:8.3f}" for m in classes.values()))
inline = c["outer_at"] - c["counting"].clip(0, 24)
print(f"\nin line (up to the outer entry): {inline.mean():.1f} a block, {(inline * runs).sum() / R:.1f} by runs")
print("checks a block: " + ", ".join(f"{k} {c[k + '_n'].mean():.2f} ({(c[k + '_n'] * runs).sum() / R:.2f} by runs)" for k in ("table", "fixed", "stack")))
print(f"checks in the table that an earlier one covers: {c['covered'].sum() / c['table_n'].sum():.3f} of them, {(c['covered'] * runs).sum() / (c['table_n'] * runs).sum():.3f} by runs")
print(f"flags saved a block {c['saved_n'].mean():.2f}, by runs {(c['saved_n'] * runs).sum() / R:.2f}")
print("\nruns of a block:")
for lo, hi in ((0, 1), (1, 2), (2, 4), (4, 16), (16, 256), (256, 4096), (4096, 1 << 60)):
    m = (runs >= lo) & (runs < hi)
    print(f"  {lo:>5} to {hi - 1 if hi < 1 << 60 else '':>5}: {100 * m.mean():5.1f}% of blocks, {100 * mine[m].sum() / mine.sum():5.1f}% of bytes, {100 * runs[m].sum() / R:6.2f}% of runs")
order = np.argsort(-runs)
cum = np.cumsum(runs[order]) / R
for q in (0.5, 0.8, 0.9, 0.95, 0.99):
    k = order[: int(np.searchsorted(cum, q)) + 1]
    print(f"  {100 * q:.0f}% of runs: {len(k):,} blocks, {mine[k].sum() / 1024:,.0f} KiB, of them in line {inline[k].sum() / 1024:,.0f} KiB")
names = "? miss-table miss-fixed miss-stack poll landing landing-returned outer-wrong returned-elsewhere interpret outer".split()
print("\npaths out of line: made, ever run")
for k in range(1, 11):
    made, ran = int(((paths & 0x7F) == k).sum()), int((paths == (k | 0x80)).sum())
    if made:
        print(f"  {names[k]:20}{made:>12,} {made / n:6.2f} a block {ran:>12,} {100 * ran / made:5.1f}%")
by = lambda x: (x * runs).sum() / R
print("\none check for several accesses, a block made / by runs")
for name in "table_n tcov tahead tgroups stack_n scov sahead sgroups saved_n restored recomputed insns".split():
    print(f"  {name:10} {c[name].mean():6.3f} {by(c[name]):6.3f}   in user code {by(c[name] * ~kernel):6.3f}")
where = saves >> 32
at = all_runs[where]
why = saves >> 24 & 0xFF
op = saves & 0xFFFFFF
print(f"\nflag saves logged: {len(saves):,}, {at.sum() / R:.3f} by runs")
for k, name in enumerate("other table stack fixed covered poll".split()):
    m = why == k
    print(f"  before {name:8} {m.sum() / n:6.3f} a block {at[m].sum() / R:6.3f} by runs")
key = np.where(op == 0xFFFFFF, op, op & 0x10FFF)
groups = np.isin(op & 0xFFF, (0x80, 0x81, 0x83, 0xC0, 0xC1, 0xD0, 0xD1, 0xD2, 0xD3, 0xF6, 0xF7, 0xFE, 0xFF, 0x1BA))
key = np.where(groups, op, key)
u, inv = np.unique(key, return_inverse=True)
s = np.bincount(inv, at) / R
total = s.sum()
for k in np.argsort(-s)[:45]:
    o = int(u[k])
    m = inv == k
    split = " ".join(f"{at[m & (why == j)].sum() / R:6.3f}" for j in range(6))
    print("  " + ("from the block before" if o == 0xFFFFFF else f"map {o >> 8 & 15} op {o & 255:02x} /{o >> 12 & 7} {'mem' if o >> 16 & 1 else 'reg'}").ljust(24) + f"{m.sum():>10,} {s[k]:6.3f} {100 * s[k] / total:5.1f}%   {split}")
if len(sys.argv) > 2:
    for line in re.findall(r"(?m)^.*(?:boot completed in|vcpu0 Counters).*$", open(sys.argv[2], errors="replace").read()):
        print(line[:3300])
