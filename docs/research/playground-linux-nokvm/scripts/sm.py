# sm.py <result.json>...: a short summary of measure_app.py results
import json, sys
for f in sys.argv[1:]:
    d = json.load(open(f)); g = lambda k, *ks: {x: d[k].get(x) for x in ks} if isinstance(d.get(k), dict) else d.get(k)
    print(f.split("/")[-1])
    for k in ("startup_cold_json", "startup_warm_json"):
        if k in d and isinstance(d[k], dict): print("  ", k, d[k].get("samples_ms"))
    for k in ("scroll_frame_stats", "transitions_frame_stats"):
        if k in d: print("  ", k, g(k, "total_frames", "janky_pct", "p50_ms", "p90_ms", "p99_ms"))
    print("  ", d.get("scroll_frames"), "|", d.get("transitions_frames"), "|", d.get("cpu_scroll_list"), d.get("cpu_transitions"))
