#!/usr/bin/env python3
"""Replays pull-request runs through linux-pool-routing.sh's rules (#3309).

    python3 -I scripts/ci/linux-pool-sim.py --from DIR [--ns-slots 4] [--fly-slots 4]

DIR holds `runs.json` (`gh api "repos/OWNER/REPO/actions/workflows/ci.yml/runs?event=pull_request&per_page=50"`)
and `jobs-<run id>.json` per run (`.../actions/runs/<id>/jobs?filter=latest&per_page=100`). Each
run's jobs keep the creation offset, pool and run time they had, scaled to the other pool by the
median ratio between the pools; a job on a hosted runner starts 6 s after it is created, one on
Namespace waits for a free machine (SLOTS_REAL, 9 s to provision), one on Fly the same. The run's
jobs are routed when its `linux-pool-routing.sh` step started, from the jobs of the other runs then
queued or running in the replay, and a policy picks each job's pool. It prints, per policy, how many
of the four Namespace-eligible lint jobs went to a hosted runner and what they cost in seconds
(created to completed). Policies: `current` (the order and counting before 2026-12-20's change),
`order` (most lost on a hosted runner first), `order+soon` (what the script does now); with `--fly-lint`, also the policies that let those jobs take a Fly runner while `--fly-keep` stay free. It models
the routing rules; real queuing at Namespace and Fly is only as good as the capacities passed.
"""
import argparse
import json
import re
import statistics
import sys
from collections import defaultdict
from datetime import datetime
from pathlib import Path

LINT4 = ("mac-cross-lint", "linux-lint", "kvm-arm64-smoke", "linux-tls-off")
OLD_ORDER = ["mac-cross-lint", "linux-lint", "kvm-arm64-smoke", "linux-tls-off", "windows-cross-lint"]
HERE = Path(__file__).resolve().parent


def ts(s):
    return datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp() if s else None


def pool_of(labels):
    labels = labels or []
    if any(x.startswith("nscloud-") for x in labels):
        return "ns"
    return "fly" if "simee-fly" in labels else "hosted"


def script_settings():
    """The order, the usual Namespace times and the soon window, read from the script itself."""
    text = (HERE / "linux-pool-routing.sh").read_text()
    order = re.search(r"^lint_jobs=\(([^)]*)\)", text, re.M).group(1).split()
    usual = json.loads(re.search(r"^ns_usual='([^']*)'", text, re.M).group(1))
    soon = int(re.search(r'soon_seconds="\$\{LINUX_POOL_NS_SOON_SECONDS:-(\d+)\}"', text).group(1))
    return order, usual, soon


def load(d):
    d = Path(d)
    runs = json.loads((d / "runs.json").read_text())
    runs = runs["workflow_runs"] if isinstance(runs, dict) else runs
    out = []
    for r in runs:
        f = d / f"jobs-{r['id']}.json"
        if not f.exists():
            continue
        jobs = json.loads(f.read_text())
        out.append((r, jobs["jobs"] if isinstance(jobs, dict) else jobs))
    return out


def medians(data):
    m = defaultdict(list)
    for _, jobs in data:
        for j in jobs:
            if j["conclusion"] == "success" and j.get("started_at") and j.get("completed_at"):
                m[(j["name"], pool_of(j["labels"]))].append(ts(j["completed_at"]) - ts(j["started_at"]))
    return {k: statistics.median(v) for k, v in m.items() if len(v) >= 3}


def runs_of(data):
    wanted = set(LINT4) | set(OLD_ORDER) | {"linux", "linux-coverage"}
    runs = []
    for r, jobs in data:
        t0 = ts(r["created_at"])
        route = t0 + 7
        for j in jobs:
            if j["name"] == "mac-route":
                for s in j.get("steps", []):
                    if "linux-pool-routing" in s["name"] and s.get("started_at"):
                        route = ts(s["started_at"]) + 1
        mine = [
            dict(name=j["name"], off=ts(j["created_at"]) - t0, pool=pool_of(j["labels"]),
                 dur=ts(j["completed_at"]) - ts(j["started_at"]))
            for j in jobs
            if j["name"] in wanted and j["conclusion"] != "skipped" and j.get("started_at") and j.get("completed_at")
        ]
        runs.append(dict(id=r["id"], t0=t0, route=route, jobs=mine))
    return sorted(runs, key=lambda x: x["route"])


def replay(runs, med, policy, caps):
    live = []
    done = []
    for run in runs:
        t = run["route"]
        view = [b for b in live if b["created"] <= t < b["end"]]
        assign = policy(t, view, {j["name"] for j in run["jobs"]})
        for j in run["jobs"]:
            p = assign.get(j["name"], "fly" if j["name"] in ("linux", "linux-coverage") else "hosted")
            a, b = med.get((j["name"], j["pool"])), med.get((j["name"], p))
            d = j["dur"] * b / a if p != j["pool"] and a and b else j["dur"]
            c = run["t0"] + j["off"]
            s = c + {"hosted": 6, "ns": 9, "fly": 1}[p]
            while p != "hosted":
                running = [x for x in live if x["pool"] == p and x["start"] <= s < x["end"]]
                if len(running) < caps[p]:
                    break
                s = min(x["end"] for x in running)
            rec = dict(name=j["name"], pool=p, created=c, start=s, end=s + d)
            live.append(rec)
            done.append(rec)
    return done


def make_policy(order, usual, soon, ns_slots, fly_slots, fly_lint=(), fly_keep=1, fly_first=False):
    """`fly_lint` names the lint jobs that may take a Fly runner while more than `fly_keep` stay free
    after `linux` is placed; with `fly_first` they try Fly before Namespace."""

    def policy(t, view, names):
        ns = fly = 0
        for b in view:
            if b["pool"] == "ns" and b["start"] <= t and b["name"] in usual and soon:
                if -soon < usual[b["name"]] - (t - b["start"]) <= soon:
                    continue
            ns += b["pool"] == "ns"
            fly += b["pool"] == "fly"
        ns_free, fly_free = max(ns_slots - ns, 0), max(fly_slots - fly, 0)
        a = {"linux-coverage": "fly"}
        if fly_free:
            a["linux"], fly_free = "fly", fly_free - 1
        elif ns_free:
            a["linux"], ns_free = "ns", ns_free - 1
        else:
            a["linux"] = "hosted"
        for n in order:
            if n in fly_lint and fly_first and fly_free > fly_keep:
                a[n], fly_free = "fly", fly_free - 1
            elif ns_free:
                a[n], ns_free = "ns", ns_free - 1
            elif n in fly_lint and fly_free > fly_keep:
                a[n], fly_free = "fly", fly_free - 1
            else:
                a[n] = "hosted"
        return a
    return policy


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--from", dest="src", required=True)
    ap.add_argument("--ns-slots", type=int, default=4)
    ap.add_argument("--fly-slots", type=int, default=4)
    ap.add_argument("--fly-lint", default="", help="JOB=SECONDS,...: lint jobs that may run on Fly, with their median there")
    ap.add_argument("--fly-keep", type=int, default=1, help="Fly runners kept free for the next `linux` (default 1)")
    args = ap.parse_args()
    data = load(args.src)
    if not data:
        sys.exit("no runs with jobs in " + args.src)
    med = medians(data)
    runs = runs_of(data)
    order, usual, soon = script_settings()
    caps = {"ns": args.ns_slots, "fly": args.fly_slots}
    fly_lint = {k: float(v) for k, v in (kv.split("=") for kv in args.fly_lint.split(",") if kv)}
    for k, v in fly_lint.items():
        med[(k, "fly")] = v
    actual = [j for r in runs for j in r["jobs"] if j["name"] in LINT4]
    print(f"{len(runs)} runs, {len(actual)} lint jobs; actual: {sum(j['pool'] == 'hosted' for j in actual)} hosted")
    print(f"{'policy':22} {'hosted':>6} {'of':>4} {'lint job seconds':>17} {'`linux` wait, s':>16}")

    def row(name, policy):
        done = replay(runs, med, policy, caps)
        lint = [j for j in done if j["name"] in LINT4]
        wait = sum(j["start"] - j["created"] for j in done if j["name"] == "linux")
        print(f"{name:22} {sum(j['pool'] == 'hosted' for j in lint):6d} {len(lint):4d} {sum(j['end'] - j['created'] for j in lint):17.0f} {wait:16.0f}")

    for name, o, s in (("current", OLD_ORDER, 0), ("order", order, 0), ("order+soon", order, soon)):
        row(name, make_policy(o, usual, s, args.ns_slots, args.fly_slots))
    if fly_lint:
        for label, first in (("+fly after Namespace", False), ("+fly before Namespace", True)):
            row(label, make_policy(order, usual, soon, args.ns_slots, args.fly_slots, fly_lint, args.fly_keep, first))

if __name__ == "__main__":
    main()
