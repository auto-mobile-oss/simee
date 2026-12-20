#!/usr/bin/env bash
# Tests linux-pool-sim.py on two synthetic runs: the second routes when the first's Namespace jobs
# have a few seconds left, so only the counting that frees them sends it to Namespace.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
command -v python3 >/dev/null 2>&1 || {
  echo "skip linux-pool-sim test: python3 not installed"
  exit 0
}
python3 -I - "$tmp" <<'PY'
import json, sys
from datetime import datetime, timezone
d = sys.argv[1]
def iso(t): return datetime.fromtimestamp(1_800_000_000 + t, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
NS = ["nscloud-ubuntu-26.04-amd64-8x16"]
usual = {"kvm-arm64-smoke": 129, "mac-cross-lint": 110, "linux-tls-off": 112, "linux-lint": 106}
def run(rid, t0, hosted_scale=1.0):
    jobs = [dict(name="mac-route", conclusion="success", labels=["ubuntu-latest"], created_at=iso(t0), started_at=iso(t0), completed_at=iso(t0 + 8),
                 steps=[dict(name="Run bash scripts/ci/linux-pool-routing.sh", started_at=iso(t0 + 5), completed_at=iso(t0 + 7))])]
    for n, s in usual.items():
        jobs.append(dict(name=n, conclusion="success", labels=NS, created_at=iso(t0 + 14), started_at=iso(t0 + 23), completed_at=iso(t0 + 23 + s)))
    return dict(id=rid, created_at=iso(t0)), jobs
runs = []
# Eight earlier runs, far apart, give the medians; the last two overlap by 10 s of Namespace time.
for i in range(8):
    runs.append(run(100 + i, i * 1000))
runs.append(run(200, 20000))
runs.append(run(201, 20121))  # routes at 20127: run 200's jobs have 0 to 24 s left
# Hosted samples, so the medians exist for the other pool.
extra = []
for i in range(3):
    r, jobs = run(300 + i, 40000 + i * 1000)
    for j in jobs[1:]:
        j["labels"] = ["ubuntu-latest"]
        j["completed_at"] = iso(40000 + i * 1000 + 23 + 2 * usual[j["name"]])
    extra.append((r, jobs))
for r, jobs in runs + extra:
    json.dump(dict(jobs=jobs), open(f"{d}/jobs-{r['id']}.json", "w"))
json.dump(dict(workflow_runs=[r for r, _ in runs + extra]), open(f"{d}/runs.json", "w"))
PY
out="$(python3 -I "$here/linux-pool-sim.py" --from "$tmp")"
echo "$out"
fails=0
check() { # name pattern
  if grep -Eq "$2" <<<"$out"; then echo "ok   $1"; else
    echo "FAIL $1: no line matching $2"
    fails=$((fails + 1))
  fi
}
check "counting every running job busy: the second run's four lint jobs go hosted" '^current +4 '
check "freeing the jobs about to end: the second run keeps Namespace" '^order\+soon +0 '

# --fly-lint: a lint job may take a Fly runner only while more than --fly-keep stay free.
fly="$(python3 -I "$here/linux-pool-sim.py" --from "$tmp" --fly-lint linux-lint=205,linux-tls-off=155 --fly-keep 4)"
soon="$(grep -E '^order\+soon ' <<<"$out" | awk '{print $4, $5}')"
keep4="$(grep -E '^\+fly before Namespace ' <<<"$fly" | awk '{print $6, $7}')"
check_eq() { # name want got
  if [[ $2 == "$3" ]]; then echo "ok   $1"; else
    echo "FAIL $1: want '$2', got '$3'"
    fails=$((fails + 1))
  fi
}
check_eq "all four Fly runners kept free: the Fly policies change nothing" "$soon" "$keep4"
free="$(python3 -I "$here/linux-pool-sim.py" --from "$tmp" --fly-lint linux-lint=205,linux-tls-off=155 --fly-keep 0)"
slower="$(awk '/^order\+soon /{a=$4} /^\+fly before Namespace /{b=$6} END{print (b > a) ? "yes" : "no"}' <<<"$free")"
check_eq "Fly first, nothing kept: slower lint jobs (205 s there against 106 on Namespace)" yes "$slower"
((fails == 0)) || exit 1
