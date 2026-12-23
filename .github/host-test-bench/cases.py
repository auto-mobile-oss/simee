"""cases.py NATIVE.json: the deliberate failure, the class D8 refuses, the crash and the class after it."""
import json, sys
v = json.load(open(sys.argv[1]))
print(json.dumps({k: x for k, x in v.items() if k not in ("results", "output")}, indent=1))
by = {}
for r in v["results"]: by.setdefault(r["class"].rsplit(".", 1)[-1], []).append(r)
for c in ("BenchFailTest", "BenchRefusedTest", "ZBenchCrashTest", "ZZBenchAfterTest"):
    for r in by.get(c, []): print(c, r["test"], r["status"], r.get("stack", "")[:300].replace("\\n", " | "))
assert v["backend_used"] == "native" and v["passed"] is False
assert {r["test"]: r["status"] for r in by["BenchFailTest"]} == {"fails": "failure", "passes": "ok"}
refused, = by["BenchRefusedTest"]
assert refused["status"] == "error" and "D8 refused it" in refused["stack"] and "one, two" in refused["stack"]
crash, = by["ZBenchCrashTest"]
assert crash["status"] == "error" and "signal" in crash["stack"], crash
assert v["status"] == "crash" and v["ending"]["during"]["test"] == "crashes", v["ending"]
after, = by["ZZBenchAfterTest"]
assert after["status"] == "error" or after["status"] == "ok", after
assert len(v["results"]) == 19 + 2 + 1 + 1 + 1, len(v["results"])
