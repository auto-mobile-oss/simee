#!/usr/bin/env bash
# Tests for scripts/ci/pr-wall-time.py against saved Actions responses (scripts/ci/testdata/pr-wall-time)
# and a synthetic run with skipped jobs:
#
#   bash scripts/test-pr-wall-time.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
script="$here/ci/pr-wall-time.py"
data="$here/ci/testdata/pr-wall-time"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-pr-wall-time.XXXXXX")
trap 'rm -rf "$work"' EXIT
if ! command -v python3 >/dev/null 2>&1; then
  echo "skip pr-wall-time test: python3 not installed"
  exit 0
fi
fails=0
# expect <description> <json file> <python expression over the report `r`, true when right>
expect() {
  if python3 -I -c 'import json,sys; r=json.load(open(sys.argv[1])); sys.exit(0 if eval(sys.argv[2]) else 1)' "$2" "$3"; then
    echo "ok   $1"
  else
    echo "FAIL $1: $3"
    fails=$((fails + 1))
  fi
}

python3 -I "$script" --from "$data" --json >"$work/real.json" || {
  echo "FAIL the saved runs: exit $?"
  exit 1
}
# Hand-read from the saved jobs: run 48923482322 was created 03:09:57Z and ci-ok completed 03:16:39Z.
expect "wall time of a saved run" "$work/real.json" \
  "[x['wall'] for x in r['runs'] if x['run']==48923482322]==[402]"
expect "the job that finished last" "$work/real.json" \
  "[x['last_job'] for x in r['runs'] if x['run']==48923482322]==['linux-coverage']"
expect "the longest job" "$work/real.json" \
  "[x['longest_job'] for x in r['runs'] if x['run']==48923418885]==['lint-test']"
expect "queue wait of a late-starting job" "$work/real.json" \
  "[j['queue'] for x in r['runs'] if x['run']==48923482322 for j in x['jobs'] if j['name']=='lint-test']==[169]"
expect "p90 of four runs is the slowest" "$work/real.json" \
  "r['summary']['runs']==4 and r['summary']['wall']['p90']==max(x['wall'] for x in r['runs'])"
expect "median wall is the middle pair's mean" "$work/real.json" \
  "r['summary']['wall']['median']==sum(sorted(x['wall'] for x in r['runs'])[1:3])/2"
expect "per-job counts of last and longest" "$work/real.json" \
  "r['summary']['jobs']['lint-test']['last_in']==2 and r['summary']['jobs']['linux-coverage']['longest_in']==2"
expect "tiny jobs are never named last or longest" "$work/real.json" \
  "all(not (x['last_job'] in ('plan','mac-route','checks','ci-ok') or x['longest_job'].startswith('mac-runner-')) for x in r['runs'])"
expect "a job skipped in some runs counts only the runs it ran" "$work/real.json" \
  "r['summary']['jobs']['ondevice-android']['runs']==2"

out=$(python3 -I "$script" --from "$data") || {
  echo "FAIL table: exit $?"
  fails=$((fails + 1))
}
if [[ $out == *"median"* && $out == *"48923482322"* && $out == *"linux-coverage"* ]]; then
  echo "ok   the table"
else
  echo "FAIL the table: $out"
  fails=$((fails + 1))
fi

# A synthetic run: `slow` ends last but is skipped (started == completed, conclusion success), `skip`
# is skipped by conclusion; `big` is the longest real job.
mkdir -p "$work/synth"
cat >"$work/synth/runs.json" <<'J'
{"total_count":1,"workflow_runs":[{"id":7}]}
J
cat >"$work/synth/jobs-7.json" <<'J'
{"total_count":6,"jobs":[
 {"name":"plan","conclusion":"success","created_at":"2026-12-01T10:00:00Z","started_at":"2026-12-01T10:00:01Z","completed_at":"2026-12-01T10:00:11Z"},
 {"name":"big","conclusion":"success","created_at":"2026-12-01T10:00:11Z","started_at":"2026-12-01T10:00:41Z","completed_at":"2026-12-01T10:05:41Z"},
 {"name":"small","conclusion":"success","created_at":"2026-12-01T10:00:11Z","started_at":"2026-12-01T10:00:12Z","completed_at":"2026-12-01T10:02:12Z"},
 {"name":"slow","conclusion":"success","created_at":"2026-12-01T10:00:11Z","started_at":"2026-12-01T10:09:00Z","completed_at":"2026-12-01T10:09:00Z"},
 {"name":"skip","conclusion":"skipped","created_at":"2026-12-01T10:00:11Z","started_at":"2026-12-01T10:08:00Z","completed_at":"2026-12-01T10:08:59Z"},
 {"name":"ci-ok","conclusion":"success","created_at":"2026-12-01T10:05:41Z","started_at":"2026-12-01T10:05:42Z","completed_at":"2026-12-01T10:05:50Z"}]}
J
python3 -I "$script" --from "$work/synth" --json >"$work/synth.json" || {
  echo "FAIL synthetic run: exit $?"
  exit 1
}
expect "skipped jobs do not end the wall time or the job list" "$work/synth.json" \
  "r['runs'][0]['wall']==350 and sorted(j['name'] for j in r['runs'][0]['jobs'])==['big','ci-ok','plan','small']"
expect "skipped jobs are not named last or longest" "$work/synth.json" \
  "r['runs'][0]['last_job']=='big' and r['runs'][0]['longest_job']=='big'"
expect "queue and run time of a job" "$work/synth.json" \
  "[(j['queue'],j['run']) for j in r['runs'][0]['jobs'] if j['name']=='big']==[(30,300)]"

# What the change reached, from the jobs that did work.
kinds=$(
  python3 -I - "$script" <<'P'
import importlib.util, sys
spec = importlib.util.spec_from_file_location("w", sys.argv[1])
w = importlib.util.module_from_spec(spec)
spec.loader.exec_module(w)
cases = [{"linux": 12}, {"linux": 170}, {"linux": 170, "lint-test (crates)": 200, "lint-test (apps)": 9},
         {"linux": 170, "lint-test (apps)": 90, "windows (rest)": 400}]
print(" ".join(w.kind([{"name": n, "run": t} for n, t in c.items()]) for c in cases))
P
)
if [[ $kinds == "docs/scripts rust mac windows" ]]; then
  echo "ok   the kind of change"
else
  echo "FAIL the kind of change: $kinds"
  fails=$((fails + 1))
fi

# A run with no finished ci-ok is left out; with none left the script fails.
mkdir -p "$work/none"
echo '[{"id":8}]' >"$work/none/runs.json"
echo '[{"name":"plan","conclusion":"success","created_at":"2026-12-01T10:00:00Z","started_at":"2026-12-01T10:00:01Z","completed_at":"2026-12-01T10:00:11Z"}]' >"$work/none/jobs-8.json"
if python3 -I "$script" --from "$work/none" >/dev/null 2>&1; then
  echo "FAIL a run without ci-ok is an error"
  fails=$((fails + 1))
else
  echo "ok   a run without ci-ok is an error"
fi
[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
