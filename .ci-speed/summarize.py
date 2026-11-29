"""Summarize an experiment's out dir: per-step wall clock, cargo's build time, nextest's run
time, and per-crate compile seconds from each cargo timing report."""
import json, os, re, sys, collections

out = sys.argv[1]
ansi = re.compile(r"\x1b\[[0-9;]*m")


def units(path):
    h = open(path, errors="replace").read()
    i = h.index("UNIT_DATA = ") + len("UNIT_DATA = ")
    j = h.index("];", i) + 1
    total = re.search(r"<td>Total time:</td><td>([^<]*)</td>", h)
    fresh = re.search(r"<td>Fresh units:</td><td>([^<]*)</td>", h)
    dirty = re.search(r"<td>Dirty units:</td><td>([^<]*)</td>", h)
    return json.loads(h[i:j]), total and total.group(1), fresh and fresh.group(1), dirty and dirty.group(1)


def secs(s):
    m = re.match(r"(?:(\d+)m )?([\d.]+)s", s)
    return (int(m.group(1) or 0) * 60 + float(m.group(2))) if m else None


rows = []
if os.path.exists(f"{out}/times.tsv"):
    for line in open(f"{out}/times.tsv"):
        label, wall, rc = line.rstrip("\n").split("\t")
        build = test = ""
        ntests = ""
        log = f"{out}/{label}.log"
        if os.path.exists(log):
            b = 0.0
            for l in open(log, errors="replace"):
                l = ansi.sub("", l)
                m = re.search(r"Finished `?\w+`? profile.* in (.*)$", l)
                if m and secs(m.group(1)) is not None:
                    b += secs(m.group(1))
                m = re.search(r"Summary \[\s*([\d.]+)s\]\s*(\d+) tests run", l)
                if m:
                    test, ntests = m.group(1), m.group(2)
            build = f"{b:.1f}" if b else ""
        fresh = dirty = ""
        if os.path.exists(f"{out}/{label}.html"):
            _, _, fresh, dirty = units(f"{out}/{label}.html")
        rows.append((label, wall, build, test, ntests, dirty, fresh, rc))

print("| step | wall s | cargo build s | tests s | tests | dirty units | fresh units | exit |")
print("|---|---:|---:|---:|---:|---:|---:|---:|")
for r in rows:
    print("| " + " | ".join(str(x) for x in r) + " |")
print()

for label, *_ in rows:
    p = f"{out}/{label}.html"
    if not os.path.exists(p):
        continue
    us, total, fresh, dirty = units(p)
    per = collections.defaultdict(lambda: [0.0, 0, collections.Counter()])
    names = []
    for u in us:
        e = per[u["name"]]
        e[0] += u["duration"]
        e[1] += 1
        for name, s in u.get("sections") or []:
            e[2][name] += s["end"] - s["start"]
            if name not in names:
                names.append(name)
    cpu = sum(e[0] for e in per.values())
    ws = sum(e[0] for n, e in per.items() if n.startswith("simee") or n == "xtask")
    sect = collections.Counter()
    for e in per.values():
        sect.update(e[2])
    sect_s = ", ".join(f"{n} {sect[n]:.0f}" for n in names)
    print(f"<details><summary>{label}: total {total}, {dirty} dirty / {fresh} fresh units, unit-seconds {cpu:.0f} (workspace crates {ws:.0f}; {sect_s})</summary>\n")
    print("| crate | units | unit s | " + " | ".join(f"{n} s" for n in names) + " |")
    print("|---|---:|---:|" + "---:|" * len(names))
    for n, e in sorted(per.items(), key=lambda kv: -kv[1][0])[:25]:
        print(f"| {n} | {e[1]} | {e[0]:.1f} | " + " | ".join(f"{e[2][x]:.1f}" for x in names) + " |")
    print("\n</details>\n")
