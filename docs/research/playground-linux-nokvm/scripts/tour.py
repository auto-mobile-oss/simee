# tour.py <out.json> <step>...: each step "tap:<text>", "swipe:<dir>", "back", "type:<text>" or "shot:<name>".
# After a step it polls `observe` until the app's texts are non-empty and changed from before (max 60 s) and records
# the call's own ms, the ms until the new screen was seen, and the screen's texts. All through `simee serve`.
import json, os, subprocess, sys, time
SIMEE = os.environ["SIMEE"]; DEV = os.environ.get("DEV", "base"); HERE = os.path.dirname(os.path.abspath(__file__))
SHOTS = os.path.join(HERE, "..", "screens")
def run(*a, t=120):
    s = time.time(); p = subprocess.run([SIMEE, *a], capture_output=True, text=True, timeout=t)
    return int((time.time() - s) * 1000), p.returncode, p.stdout, p.stderr
def texts():
    ms, rc, out, err = run("observe", DEV)
    try:
        d = json.loads(out.splitlines()[0])
    except Exception:
        return ms, None, {}
    seen = []
    def walk(n):
        if isinstance(n, dict):
            for k in ("text", "content_desc"):
                v = n.get(k)
                if v and v not in seen: seen.append(v if len(v) < 50 else v[:47] + "...")
            for v in n.values():
                if isinstance(v, (dict, list)): walk(v)
        elif isinstance(n, list):
            for v in n: walk(v)
    for w in d.get("windows", []):
        if w.get("app", "").startswith("dev.jasonpearson"): walk(w)
    return ms, seen, {"backend": d.get("backend_used"), "read_ms": d.get("read_ms")}
results = []
_, before, _ = texts()
for step in sys.argv[2:]:
    kind, _, arg = step.partition(":")
    rec = {"step": step}
    t0 = time.time()
    if kind == "tap": ms, rc, out, err = run("tap", DEV, "--on", arg)
    elif kind == "swipe": ms, rc, out, err = run("swipe", DEV, "--direction", arg)
    elif kind == "back": ms, rc, out, err = run("key", DEV, "KEYCODE_BACK")
    elif kind == "type": ms, rc, out, err = run("type", DEV, arg)
    elif kind == "shot":
        ms, rc, out, err = run("screenshot", DEV, os.path.join(SHOTS, arg + ".png")); results.append({"step": step, "call_ms": ms, "rc": rc}); continue
    else: raise SystemExit("bad step " + step)
    rec.update(call_ms=ms, rc=rc, err=err.strip()[:200])
    cur = None
    while time.time() - t0 < 60:
        _, cur, meta = texts()
        if cur and cur != before: break
        time.sleep(0.3)
    rec["to_changed_screen_ms"] = int((time.time() - t0) * 1000) if cur and cur != before else None
    rec["texts"] = cur; before = cur or before
    results.append(rec)
    print(json.dumps(rec)[:400], flush=True)
json.dump(results, open(sys.argv[1], "w"), indent=1)
