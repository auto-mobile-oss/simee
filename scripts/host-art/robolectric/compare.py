"""compare.py GRADLE_RESULTS_DIR ART_JSONL CLASSES: per test, Gradle's result against host ART's; ART-only failures grouped."""
import collections, glob, json, re, sys
import xml.etree.ElementTree as E

names = set(open(sys.argv[3]).read().split())
norm = lambda s: "".join(chr(ord(c) - 0x3100) if 0x3100 <= ord(c) < 0x3180 else c for c in s)
g = {}
for f in glob.glob(sys.argv[1] + "/*.xml"):
    for c in E.parse(f).getroot().iter("testcase"):
        if c.get("classname") in names:
            bad = c.find("failure") is not None or c.find("error") is not None
            g[c.get("classname"), c.get("name")] = "fail" if bad else "skip" if c.find("skipped") is not None else "ok"
a, why, whole = {}, {}, collections.Counter()
begun = None
for l in open(sys.argv[2]):
    e = json.loads(l)
    if e["event"] == "started":
        begun = e
    if e["event"] == "finished":
        begun = None
        k = (norm(e["class"]), norm(e["test"]))
        a[k] = {"ok": "ok", "ignored": "skip", "assumption_failure": "skip"}.get(e["status"], "fail")
        if a[k] == "fail":
            why[k] = e.get("stack", "")
if begun:
    print("DIED IN", begun)
both = collections.Counter((g.get(k, "absent"), a.get(k, "absent")) for k in set(g) | set(a))
print("Gradle/ART:", ", ".join(f"{x}/{y} {n}" for (x, y), n in sorted(both.items(), key=lambda t: -t[1])))
groups = collections.defaultdict(list)
for k, s in why.items():
    if g.get(k) == "fail":
        continue
    ls = s.splitlines()
    causes = [l for l in ls if l.startswith("Caused by:")]
    head = causes[-1][11:] if causes else ls[0] if ls else ""
    i = ls.index(causes[-1]) if causes else 0
    at = [l.strip() for l in ls[i + 1:] if l.strip().startswith("at ")][:2]
    head = re.sub(r"0x[0-9a-f]+|@[0-9a-f]+|\d{3,}", "N", head)
    groups[head[:220] + " | " + " ".join(at[:1])[:120]].append((k, s))
for h, ks in sorted(groups.items(), key=lambda t: -len(t[1])):
    print(len(ks), h, "e.g.", ks[0][0][0].split(".")[-1] + "#" + ks[0][0][1][:60])
print("\nmissing on ART:", [k for k in g if k not in a][:20])
for h, ks in sorted(groups.items(), key=lambda t: -len(t[1])):
    print("\n==", h, "\n", ks[0][1][:3500])
