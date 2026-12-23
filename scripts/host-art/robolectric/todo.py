"""todo.py PART TODO RESULTS: after a run that died, TODO keeps the classes that never finished; the
one it died in is dropped, and the test that killed it is added to RESULTS as an abort."""
import json, sys

part, todo, results = sys.argv[1:]
ev = []
for l in open(part):
    try:
        ev.append(json.loads(l))
    except ValueError:
        pass
names = open(todo).read().split()
left = []
if not any(e["event"] == "done" for e in ev):
    seen = [e["class"] for e in ev if e.get("class") in names]
    at = names.index(seen[-1]) if seen else 0
    last = ev[-1] if ev else {"event": "none"}
    print("ABORT in", names[at], last.get("test"))
    if last["event"] == "started":
        with open(results, "a") as o:
            o.write(json.dumps({"event": "finished", "class": last["class"], "test": last["test"], "status": "error", "ms": 0, "stack": "ABORT of the runtime"}) + "\n")
    left = names[at + 1 :]
open(todo, "w").write("".join(n + "\n" for n in left))
