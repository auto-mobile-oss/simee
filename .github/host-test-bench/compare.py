"""compare.py NATIVE.json STOCK.json [--tests N] [--allow-refused]: the two answers agree test by test."""
import collections, json, sys
n, s = (json.load(open(p)) for p in sys.argv[1:3])
want = int(sys.argv[sys.argv.index("--tests") + 1]) if "--tests" in sys.argv else None
print("native:", n.get("summary"), n["status"], "prepare_ms", n.get("prepare_ms"), "wall_ms", n["duration_ms"], n.get("runtime"))
print("stock: ", s.get("summary"), s["status"], "wall_ms", s["duration_ms"], s.get("gradle"))
for v in (n, s):
    print("  notes:", v.get("notes"), "fallback:", v.get("fallback_reason"))
assert (n["backend_used"], s["backend_used"]) == ("native", "stock"), (n["backend_used"], s["backend_used"])
refused = [r for r in n["results"] if r["test"] == "<class>" and "D8 refused" in r.get("stack", "")]
gone = {r["class"] for r in refused}
if refused:
    print(len(refused), "class(es) D8 refused:", sorted(gone))
    assert "--allow-refused" in sys.argv
def table(v, native):
    c = collections.Counter()
    for r in v["results"]:
        if r["class"] in gone or any(r["class"].startswith(g + "$") for g in gone): continue
        # Gradle writes an assumption failure as skipped.
        c[(r["class"], r["test"], {"assumption_failure": "ignored"}.get(r["status"], r["status"]))] += 1
    return c
a, b = table(n, True), table(s, False)
for k in sorted((a - b).keys())[:40]: print("only native:", k)
for k in sorted((b - a).keys())[:40]: print("only stock: ", k)
print(sum(a.values()), "native and", sum(b.values()), "stock results compared,", sum((a & b).values()), "the same,", sum((a - b).values()), "only native,", sum((b - a).values()), "only stock")
assert a == b, "the backends disagree"
if want is not None: assert sum(a.values()) == want, sum(a.values())
