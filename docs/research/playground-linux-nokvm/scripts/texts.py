# texts.py: reads one observe frame (a JSON line) on stdin, prints the visible texts and descriptions of the app's window.
import json, sys
d = json.loads(sys.stdin.readline())
out = []
def walk(n):
    if isinstance(n, dict):
        t = n.get("text") or n.get("content_desc") or n.get("contentDescription")
        if t: out.append(t if len(t) < 60 else t[:57] + "...")
        for v in n.values():
            if isinstance(v, (dict, list)): walk(v)
    elif isinstance(n, list):
        for v in n: walk(v)
for w in d.get("windows", []):
    if w.get("app", "").startswith("dev.jasonpearson"): walk(w)
seen = []
for t in out:
    if t not in seen: seen.append(t)
print(" | ".join(seen))
print("backend=%s read_ms=%s" % (d.get("backend_used"), d.get("read_ms")), file=sys.stderr)
