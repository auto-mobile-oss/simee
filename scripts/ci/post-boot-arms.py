#!/usr/bin/env python3
"""post-boot-arms.sh's result: DIR... (one per machine) -> each arm's medians and its change against `base` in the same round."""
import collections, glob, json, os, re, statistics as st, sys

NAMES = ["Boot, s", "Quiet after boot, s", "Start to quiet, s", "Guest CPU to 40 s", "emu CPU to 40 s", "logcat", "kswapd0", "llvmpipe"]


def total(s, key, want=None):
    return sum(t for n, t in s[key].values() if want is None or want(n)) / 100


def one(path):
    ss = json.load(open(path))["samples"]
    boot = float(re.search(r"boot completed in ([0-9.]+)s", open(path[:-5] + ".log", errors="replace").read()).group(1))
    cpu = [(s["t"], total(s, "host")) for s in ss]

    def spent(key, want=None):
        last, got = {}, 0
        for s in ss:
            if s["t"] > 40:
                break
            for k, (n, t) in s[key].items():
                if want is None or want(n):
                    got += t - last.get(k, t if s is ss[0] else 0)
                    last[k] = t
        return got / 100

    quiet = None
    for i, (t, c) in enumerate(cpu):
        later = next(((u, d) for u, d in cpu[i:] if u >= t + 4), None)
        if later is None:
            break
        if (later[1] - c) / (later[0] - t) < 0.5:
            quiet = t
            break
    quiet = 45.0 if quiet is None else quiet
    return [boot, quiet, boot + quiet, spent("guest"), spent("host"), spent("guest", lambda n: n == "logcat"),
            spent("guest", lambda n: n == "kswapd0"), spent("host", lambda n: n.startswith("llvmpipe"))]


runs = collections.defaultdict(dict)
for d in sys.argv[1:]:
    for p in sorted(glob.glob(os.path.join(d, "*-[0-9]*.json"))):
        arm, r = os.path.basename(p)[:-5].rsplit("-", 1)
        try:
            runs[arm][(d, r)] = one(p)
        except Exception as e:
            print(f"{p}: {e}", file=sys.stderr)
print("| Arm | Boots | " + " | ".join(NAMES) + " |\n|---|---|" + "---|" * len(NAMES))
for a, v in sorted(runs.items()):
    print(f"| {a} | {len(v)} | " + " | ".join(f"{st.median(c):.2f}" for c in zip(*v.values())) + " |")
print("\nChange against `base` in the same round, mean, with twice its standard error:\n")
print("| Arm | Pairs | " + " | ".join(NAMES) + " |\n|---|---|" + "---|" * len(NAMES))
for a, v in sorted(runs.items()):
    keys = [k for k in v if k in runs["base"]]
    if a == "base" or len(keys) < 2:
        continue
    cells = []
    for i in range(len(NAMES)):
        d = [v[k][i] - runs["base"][k][i] for k in keys]
        cells.append(f"{st.mean(d):+.2f} ± {2 * st.stdev(d) / len(d) ** 0.5:.2f}")
    print(f"| {a} | {len(keys)} | " + " | ".join(cells) + " |")
