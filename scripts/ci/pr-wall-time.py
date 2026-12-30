#!/usr/bin/env python3
"""Wall time to ci-ok of pull requests or of pushes to main, and each job's queue wait and run time (#3428).

    python3 -I scripts/ci/pr-wall-time.py [--event push] [--runs N | --since TIME [--until TIME]] [--json]
    python3 -I scripts/ci/pr-wall-time.py --from DIR [--json]

Live, it reads `gh api` for the last N successful pull-request runs of ci.yml (or those created
since a date or time; with `--event push`, of main's pushes) and each run's `jobs?filter=latest`. Offline (`--from DIR`) it reads `runs.json`
(the `workflow_runs` array, or the whole answer) and `jobs-<run id>.json` (the `jobs` array, or the
whole answer) saved from the same calls.

Definitions follow docs/build.md "Comparing a CI change": wall time runs from the first job's
`created_at` to `ci-ok`'s `completed_at`; queue wait is `started_at` minus `created_at`; run time is
`completed_at` minus `started_at`. A skipped job (conclusion `skipped`, or started == completed) is
left out. The longest and last jobs are named among the jobs that are not tiny ones (a run that ran
only tiny jobs names one of them).

The runs are also split by what the change reached, read from the jobs that did work: `windows` (the Windows jobs
ran), `mac` (else `lint-test` did), `rust` (else `linux` did more than decide its scope) or `docs/scripts`.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import statistics
import subprocess
import sys
from datetime import datetime
from pathlib import Path

REPO = "auto-mobile-oss/simee"
WORKFLOW = "ci.yml"
FINAL_JOB = "ci-ok"
# Jobs that are a few seconds of bookkeeping, never "the job that took longest".
TINY = ("plan", "runner-scope", "mac-route", "checks", "ci-ok", "cache-usage")
TINY_PREFIXES = ("mac-runner-",)


def ts(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()


def is_tiny(name):
    return name in TINY or name.startswith(TINY_PREFIXES)


def job_times(job):
    """(queue, run) seconds of a job that ran, else None (skipped, unfinished)."""
    if job.get("conclusion") == "skipped" or not job.get("started_at") or not job.get("completed_at"):
        return None
    created, started, done = ts(job["created_at"]), ts(job["started_at"]), ts(job["completed_at"])
    if started == done:
        return None
    return max(0.0, started - created), max(0.0, done - started)


def analyze(run_id, jobs):
    """One run's report, or None when it has no finished ci-ok."""
    final = next((j for j in jobs if j["name"] == FINAL_JOB and j.get("completed_at")), None)
    if final is None or not jobs:
        return None
    first = min(ts(j["created_at"]) for j in jobs)
    rows = []
    for j in jobs:
        t = job_times(j)
        if t:
            rows.append({"name": j["name"], "queue": t[0], "run": t[1], "end": ts(j["completed_at"])})
    big = [r for r in rows if not is_tiny(r["name"])]
    last = max(big or rows, key=lambda r: r["end"], default=None)
    longest = max(big or rows, key=lambda r: r["run"], default=None)
    return {
        "run": run_id,
        "wall": ts(final["completed_at"]) - first,
        "kind": kind(rows),
        "jobs": [{k: r[k] for k in ("name", "queue", "run")} for r in rows],
        "last_job": last["name"] if last else None,
        "longest_job": longest["name"] if longest else None,
    }


def kind(jobs):
    """What the change reached, from the jobs that did work (a scoped-out Linux job takes under 45 s)."""
    ran = {j["name"].split(" ")[0]: j["run"] for j in sorted(jobs, key=lambda j: j["run"])}
    if "windows" in ran:
        return "windows"
    if "lint-test" in ran:
        return "mac"
    return "rust" if ran.get("linux", 0) >= 45 else "docs/scripts"


def pct(values, q):
    """Nearest-rank percentile, so a published p90 is a value that was observed."""
    s = sorted(values)
    return s[max(0, -(-len(s) * q // 100) - 1)]


def summarize(reports):
    def stats(values):
        return {"median": statistics.median(values), "p90": pct(values, 90)} if values else None

    per_job = {}
    last_count = {}
    longest_count = {}
    for r in reports:
        for j in r["jobs"]:
            per_job.setdefault(j["name"], []).append(j)
        if r["last_job"]:
            last_count[r["last_job"]] = last_count.get(r["last_job"], 0) + 1
        if r["longest_job"]:
            longest_count[r["longest_job"]] = longest_count.get(r["longest_job"], 0) + 1
    jobs = {
        name: {
            "runs": len(v),
            "queue": stats([j["queue"] for j in v]),
            "run": stats([j["run"] for j in v]),
            "last_in": last_count.get(name, 0),
            "longest_in": longest_count.get(name, 0),
        }
        for name, v in per_job.items()
    }
    kinds = {}
    for r in reports:
        kinds.setdefault(r["kind"], []).append(r["wall"])
    return {
        "runs": len(reports),
        "wall": stats([r["wall"] for r in reports]),
        "kinds": {k: {"runs": len(v), "wall": stats(v)} for k, v in kinds.items()},
        "jobs": jobs,
    }


def fmt(seconds):
    s = int(round(seconds))
    return f"{s // 60}m{s % 60:02d}s"


def table(reports, summary):
    out = [f"{'run':<13}{'wall':>8}  {'last job':<20}longest job"]
    for r in reports:
        out.append(f"{r['run']:<13}{fmt(r['wall']):>8}  {r['last_job'] or '-':<20}{r['longest_job'] or '-'}")
    w = summary["wall"]
    if w:
        out.append(f"{'median':<13}{fmt(w['median']):>8}   p90 {fmt(w['p90'])}  over {summary['runs']} runs")
    for k, v in sorted(summary["kinds"].items(), key=lambda kv: -kv[1]["wall"]["median"]):
        out.append(f"  {k:<11}{fmt(v['wall']['median']):>8}   p90 {fmt(v['wall']['p90'])}  over {v['runs']} runs")
    out.append("")
    out.append(f"{'job':<24}{'runs':>5}{'queue med':>11}{'queue p90':>11}{'run med':>9}{'run p90':>9}{'last':>6}{'longest':>8}")
    for name, j in sorted(summary["jobs"].items(), key=lambda kv: -kv[1]["run"]["median"]):
        out.append(
            f"{name:<24}{j['runs']:>5}{fmt(j['queue']['median']):>11}{fmt(j['queue']['p90']):>11}"
            f"{fmt(j['run']['median']):>9}{fmt(j['run']['p90']):>9}{j['last_in']:>6}{j['longest_in']:>8}"
        )
    return "\n".join(out)


def gh(path, jq, extra=()):
    cmd = ["gh", "api", *extra, path, "--jq", jq]
    p = subprocess.run(cmd, capture_output=True, text=True)
    if p.returncode != 0:
        sys.exit(f"pr-wall-time: {' '.join(cmd)} failed: {p.stderr.strip()}")
    return [json.loads(line) for line in p.stdout.splitlines() if line.strip()]


def live(args):
    query = f"repos/{REPO}/actions/workflows/{WORKFLOW}/runs?event={args.event}&status=success&per_page={min(args.runs, 100)}"
    if args.event == "push":
        query += "&branch=main"
    if args.since:
        query += f"&created={args.since}..{args.until or '*'}"
    runs = gh(query, ".workflow_runs[]", ["--paginate"] if args.since or args.runs > 100 else [])
    if not args.since:
        runs = runs[: args.runs]

    def jobs_of(run):
        return run["id"], gh(f"repos/{REPO}/actions/runs/{run['id']}/jobs?filter=latest&per_page=100", ".jobs[]", ["--paginate"])

    with ThreadPoolExecutor(max_workers=8) as pool:  # one `gh` call per run; a week is hundreds
        return list(pool.map(jobs_of, runs))


def offline(directory):
    d = Path(directory)
    runs = json.loads((d / "runs.json").read_text())
    runs = runs["workflow_runs"] if isinstance(runs, dict) else runs
    pairs = []
    for r in runs:
        jobs = json.loads((d / f"jobs-{r['id']}.json").read_text())
        pairs.append((r["id"], jobs["jobs"] if isinstance(jobs, dict) else jobs))
    return pairs


def main(argv):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--event", choices=("pull_request", "push"), default="pull_request", help="push: main's runs")
    ap.add_argument("--runs", type=int, default=20, help="last N successful runs (default 20)")
    ap.add_argument("--since", help="runs created on or after this date or UTC time (2026-12-24T04:00:00Z); replaces --runs")
    ap.add_argument("--until", help="with --since, runs created up to this date or time")
    ap.add_argument("--from", dest="source", metavar="DIR", help="read runs.json and jobs-<id>.json from DIR, not gh")
    ap.add_argument("--json", action="store_true", help="print JSON, not a table")
    args = ap.parse_args(argv)
    if args.runs < 1:
        ap.error("--runs must be at least 1")
    if args.until and not args.since:
        ap.error("--until needs --since")
    pairs = offline(args.source) if args.source else live(args)
    reports = [r for r in (analyze(i, jobs) for i, jobs in pairs) if r]
    if not reports:
        sys.exit("pr-wall-time: no run with a finished ci-ok")
    summary = summarize(reports)
    if args.json:
        print(json.dumps({"summary": summary, "runs": reports}, indent=2))
    else:
        print(table(reports, summary))


if __name__ == "__main__":
    main(sys.argv[1:])
