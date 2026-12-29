# measure_app.py <label> <avd> <out.json> [--pidfile F]
# On a booted device with the Playground installed (one `simee serve` running): every per-app measurement of REPORT.md.
# CPU is read from /proc: the emu process's utime+stime (jiffies, 100 Hz) and the host's /proc/stat, so "cores" are
# jiffies / elapsed time, and steal is the host's steal jiffies over the same window.
import json, os, statistics as st, subprocess, sys, time, re
SIMEE = os.environ["SIMEE"]; PKG = os.environ["PKG"]; RES = os.environ["RES"]
label, avd, out = sys.argv[1:4]
pid = int(open(sys.argv[5] if len(sys.argv) > 5 else f"{RES}/{label}.pid").read())
HZ = os.sysconf("SC_CLK_TCK")
def simee(*a, t=600):
    s = time.time(); p = subprocess.run([SIMEE, *a], capture_output=True, text=True, timeout=t)
    return (time.time() - s) * 1000, p.returncode, p.stdout, p.stderr
def host():
    f = open("/proc/stat").readline().split()[1:]
    f = list(map(int, f)); return {"busy": f[0] + f[1] + f[2] + f[5] + f[6], "idle": f[3] + f[4], "steal": f[7]}
def proc():
    p = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split(); return int(p[11]) + int(p[12])
class Win:
    def __enter__(self): self.t = time.time(); self.h = host(); self.p = proc(); return self
    def __exit__(self, *a):
        dt = time.time() - self.t; h = host()
        self.r = {"seconds": round(dt, 1), "emu_cores": round((proc() - self.p) / HZ / dt, 2),
                  "host_busy_cores": round((h["busy"] - self.h["busy"]) / HZ / dt, 2),
                  "steal_cores": round((h["steal"] - self.h["steal"]) / HZ / dt, 3)}
def stats(xs): return {"n": len(xs), "median": round(st.median(xs)), "min": round(min(xs)), "max": round(max(xs)), "all": [round(x) for x in xs]}
R = {"label": label, "avd": avd, "pid": pid}
def intent(uri): simee("intent", avd, "--action", "android.intent.action.VIEW", "--data", uri)
def settle(s=3): time.sleep(s)

# 0. the app is installed and in front, once
simee("launch", avd, PKG, "--wait-foreground"); settle(10)
QUICK = os.environ.get("QUICK") == "1"   # QUICK=1: only app starts, scrolling and screen changes
# 1. idle: 60 s, nothing sent, the launcher-less app on its first screen
if not QUICK:
    with Win() as w: time.sleep(60)
    R["cpu_idle_app_foreground"] = w.r
# 2. per call
ops = {}
for name, args in () if QUICK else (("observe", ["observe", avd]), ("screenshot", ["screenshot", avd, "/tmp/m.png"]),
                   ("tap_xy", ["tap", avd, "10", "500"]), ("key_back", ["key", avd, "KEYCODE_BACK"])):
    ms = []
    for _ in range(7):
        m, rc, o, e = simee(*args)
        ms.append(m); time.sleep(1.0)
    ops[name] = stats(ms)
if ops: R["per_call_ms"] = ops
# 3. app starts
for kind in ("cold", "warm"):
    m, rc, o, e = simee("startup-time", avd, PKG, "--kind", kind, "--runs", "3")
    R["startup_" + kind] = {"call_ms": round(m), "rc": rc, "out": o.strip()[:300], "err": e.strip()[:200]}
m, rc, o, e = simee("call", "startup_time", json.dumps({"device": avd, "bundle_id": PKG, "kind": "cold", "runs": 3}))
try: R["startup_cold_json"] = json.loads(o)
except Exception: R["startup_cold_json"] = o[:300]
m, rc, o, e = simee("call", "startup_time", json.dumps({"device": avd, "bundle_id": PKG, "kind": "warm", "runs": 3}))
try: R["startup_warm_json"] = json.loads(o)
except Exception: R["startup_warm_json"] = o[:300]
# 4. scrolling the Performance List
def frame(tag):
    m, rc, o, e = simee("call", "frame_stats", json.dumps({"device": avd, "bundle_id": PKG}))
    try: R[tag + "_frame_stats"] = json.loads(o)
    except Exception: R[tag + "_frame_stats"] = o[:400]
    m, rc, o, e = simee("frames", avd); R[tag + "_frames"] = o.strip()[:300]
simee("launch", avd, PKG, "--wait-foreground"); intent("automobile://playground/demos/perf/list"); settle(8)
simee("call", "frame_stats", json.dumps({"device": avd, "bundle_id": PKG, "reset": True})); settle(2)
with Win() as w:
    for i in range(12):
        a = ("270", "750", "270", "250") if i % 2 == 0 else ("270", "250", "270", "750")
        simee("swipe", avd, *a, "--duration", "700")
R["cpu_scroll_list"] = w.r; frame("scroll")
# 5. moving between screens: Demos <-> Startup, Demos <-> UX start
intent("automobile://playground/demos"); settle(6)
simee("call", "frame_stats", json.dumps({"device": avd, "bundle_id": PKG, "reset": True})); settle(2)
with Win() as w:
    for i in range(5):
        intent("automobile://playground/demos/perf/startup"); settle(2); simee("key", avd, "KEYCODE_BACK"); settle(2)
        intent("automobile://playground/settings"); settle(2); intent("automobile://playground/home"); settle(2)
R["cpu_transitions"] = w.r; frame("transitions")
# 6. exploring (from a fresh start of the app)
simee("launch", avd, PKG, "--wait-foreground"); settle(8)
if QUICK: json.dump(R, open(out, "w"), indent=1); print(json.dumps(R)[:2500]); sys.exit(0)
with Win() as w: m, rc, o, e = simee("explore", avd, PKG, "--max-interactions", "10", "--timeout-ms", "600000")
R["cpu_explore"] = w.r; R["explore_10"] = {"ms": round(m), "rc": rc, "out": re.sub(r"\s+", " ", o)[:300]}
# 7. memory
m, rc, o, e = simee("call", "memory", json.dumps({"device": avd}))
try: R["memory"] = json.loads(o)
except Exception: R["memory"] = o[:300]
m, rc, o, e = simee("call", "mem_meminfo", json.dumps({"device": avd, "bundle_id": PKG}))
try:
    d = json.loads(o); R["mem_meminfo"] = {k: d[k] for k in d if k in ("total", "total_pss", "pss_total", "categories", "summary", "pid", "objects")} or o[:800]
except Exception: R["mem_meminfo"] = o[:300]
R["emu_status"] = {k: v.strip() for k, v in (l.split(":", 1) for l in open(f"/proc/{pid}/status") if l.startswith(("VmRSS", "VmHWM")))}
json.dump(R, open(out, "w"), indent=1)
print(json.dumps(R)[:2500])
