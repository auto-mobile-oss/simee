"""nested.py NATIVE AUTO INTACT: a real @Nested class D8 refuses, by its outer class's name."""
import json
import sys

native, auto, intact = (json.load(open(p)) for p in sys.argv[1:])
rows = lambda v: sorted((r["class"], r["test"], r["status"]) for r in v["results"])
for v in (native, auto, intact):
    print(v["backend_used"], v["passed"], v["summary"], v.get("fallback_reason"), *rows(v), sep="\n  ")
assert native["backend_used"] == "native" and not native["passed"]
assert rows(native) == [
    ("BenchNestedTest", "<class>", "error"),
    ("BenchNestedTest", "outer()", "ok"),
    ("BenchNestedTest$Refused", "<class>", "error"),
]
assert auto["backend_used"] == "stock" and auto["passed"] and "BenchNestedTest$Refused" in auto["fallback_reason"]
assert len(auto["results"]) == 3
assert intact["backend_used"] == "native" and rows(intact) == [("BenchNestedTest$Intact", "good()", "ok")]
