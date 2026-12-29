# compare.py <results dir> <armA> <armB> [--md]: median (min-max) of every measure of the runs <arm>-<n> in the directory.
import glob, json, os, re, statistics as st, sys
res, arms = sys.argv[1], sys.argv[2:4]
def load(arm):
    runs = []
    for f in sorted(glob.glob(f"{res}/{arm}-[0-9]*.app.json")):
        n = re.search(r"-(\d+)\.app\.json", f).group(1)
        a = json.load(open(f)); b = json.load(open(f"{res}/{arm}-{n}.boot.json")); fs = json.load(open(f"{res}/{arm}-{n}.first.json"))
        runs.append((n, a, b, fs))
    return runs
def fps(s):
    m = re.match(r"([\d.]+) fps", s or ""); return float(m.group(1)) if m else None
def get(a, b, fs, k):
    fsq = lambda x: a.get(x) if isinstance(a.get(x), dict) else {}
    pm = a.get("per_call_ms", {})
    table = {
     "boot to sys.boot_completed (s)": lambda: b["boot_completed_ms"] / 1000,
     "boot to launcher in front (s)": lambda: b["launcher_ms"] / 1000,
     "emu start to the app's first screen usable (s)": lambda: fs["first_screen_ms"] / 1000,
     "cold start, median of 3 (s)": lambda: a["startup_cold_json"]["median_ms"] / 1000,
     "warm start, median of 3 (s)": lambda: a["startup_warm_json"]["median_ms"] / 1000,
     "list scroll: frame p50 (ms)": lambda: a["scroll_frame_stats"]["p50_ms"],
     "list scroll: frame p90 (ms)": lambda: a["scroll_frame_stats"]["p90_ms"],
     "list scroll: janky frames (%)": lambda: a["scroll_frame_stats"]["janky_pct"],
     "list scroll: frames drawn in 12 swipes (gfxinfo)": lambda: a["scroll_frame_stats"]["total_frames"],
     "list scroll: fps (frames monitor, last 5 s)": lambda: fps(a["scroll_frames"]),
     "screen changes: frame p50 (ms)": lambda: a["transitions_frame_stats"]["p50_ms"],
     "screen changes: frame p90 (ms)": lambda: a["transitions_frame_stats"]["p90_ms"],
     "screen changes: janky frames (%)": lambda: a["transitions_frame_stats"]["janky_pct"],
     "observe call (ms)": lambda: pm["observe"]["median"],
     "screenshot call (ms)": lambda: pm["screenshot"]["median"],
     "tap call (ms)": lambda: pm["tap_xy"]["median"],
     "explore, 10 interactions (s)": lambda: a["explore_10"]["ms"] / 1000,
     "host CPU idle, app in front (emu cores)": lambda: a["cpu_idle_app_foreground"]["emu_cores"],
     "host CPU scrolling (emu cores)": lambda: a["cpu_scroll_list"]["emu_cores"],
     "host CPU screen changes (emu cores)": lambda: a["cpu_transitions"]["emu_cores"],
     "host CPU exploring (emu cores)": lambda: a["cpu_explore"]["emu_cores"],
     "emu RSS at the end (MiB)": lambda: int(a["emu_status"]["VmRSS"].split()[0]) / 1024,
     "emu peak RSS (MiB)": lambda: int(a["emu_status"]["VmHWM"].split()[0]) / 1024,
     "guest RAM resident (MiB, console `memory`)": lambda: a["memory"]["guest_ram_resident_bytes"] / 2**20,
     "app PSS (MiB, mem_meminfo)": lambda: a["mem_meminfo"]["total"]["pss_bytes"] / 2**20,
     "host steal during boot (jiffies of %d)" % 0: lambda: b["host_jiffies"]["steal"],
     "host steal, idle window (cores)": lambda: a["cpu_idle_app_foreground"]["steal_cores"],
    }
    return table
def vals(runs, k):
    out = []
    for n, a, b, fs in runs:
        try:
            v = get(a, b, fs, k)[k]()
            if v is not None: out.append(v)
        except Exception: pass
    return out
A, B = load(arms[0]), load(arms[1])
fmt = lambda xs: "n/a" if not xs else f"{st.median(xs):.4g} ({min(xs):.4g}-{max(xs):.4g})"
print(f"| measure | {arms[0]} (n={len(A)}) | {arms[1]} (n={len(B)}) |\n|---|---|---|")
keys = list(get({}, {}, {}, None).keys())
for k in keys:
    xs, ys = vals(A, k), vals(B, k)
    print(f"| {k} | {fmt(xs)} | {fmt(ys)} |")
