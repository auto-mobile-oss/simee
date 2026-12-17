#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/rerun-infra.sh against a stub gh (jq is the real one): each match and each
# refusal, on recorded job JSON.
#
#   bash scripts/ci/test-rerun-infra.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-rerun-infra.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
has() { if grep -Fiq -- "$1" "$work/out" 2>/dev/null; then echo ok; else echo no; fi; }
hasnt() { if grep -Fq -- "$1" "$work/out" 2>/dev/null; then echo no; else echo ok; fi; }

bin="$work/bin"
mkdir -p "$bin"
cat >"$bin/gh" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_LOG"
case "$*" in
  *"-X POST"*"/rerun-failed-jobs") ;;
  "api --paginate "*"/jobs?"*) cat "$FAKE_JOBS" ;;
  "api "*"/annotations"*) cat "$FAKE_NOTES" ;;
  "api "*"/jobs/"*"/logs") cat "$FAKE_JOBLOG" ;;
  "api "*"/actions/runs/"*) cat "$FAKE_RUN" ;;
esac
STUB
chmod +x "$bin/gh"

run_json() { # conclusion attempt
  printf '{"name":"CI","conclusion":"%s","run_attempt":%s}\n' "$1" "$2" >"$work/run.json"
}
# job ID NAME CONCLUSION STEPS_JSON
job() {
  printf '{"id":%s,"name":"%s","conclusion":"%s","runner_name":"GitHub Actions 7","labels":["ubuntu-latest"],"created_at":"2026-12-17T10:00:00Z","started_at":"2026-12-17T10:00:12Z","steps":%s}' "$1" "$2" "$3" "$4"
}
step() { printf '{"number":%s,"name":"%s","conclusion":"%s"}' "$1" "$2" "$3"; }

go() { # label expected-rerun(yes|no) jobs...  (env FAKE_NOTES_TEXT, FAKE_LOG_TEXT set by the caller)
  local label=$1 want=$2
  shift 2
  local IFS=,
  printf '{"jobs":[%s]}\n' "$*" >"$work/jobs.json"
  unset IFS
  : >"$work/log"
  printf '%s' "${NOTES:-[]}" >"$work/notes.json"
  printf '%s\n' "${JOBLOG:-}" >"$work/joblog.txt"
  FAKE_LOG="$work/log" FAKE_JOBS="$work/jobs.json" FAKE_RUN="$work/run.json" FAKE_NOTES="$work/notes.json" \
    FAKE_JOBLOG="$work/joblog.txt" PATH="$bin:$PATH" GITHUB_REPOSITORY=o/r RERUN_RUN_ID=42 \
    bash "$here/rerun-infra.sh" >"$work/out" 2>&1
  local rc=$?
  check "$label: exits 0" "$([ $rc = 0 ] && echo ok || echo no)"
  if [ "$want" = yes ]; then
    check "$label: reruns" "$(grep -q 'rerun-failed-jobs' "$work/log" && echo ok || echo no)"
  else
    check "$label: no rerun" "$(grep -q 'rerun-failed-jobs' "$work/log" && echo no || echo ok)"
  fi
  NOTES='' JOBLOG=''
}

ok_steps="[$(step 1 'Set up job' success),$(step 2 'Run actions/checkout@abc # v7' success),$(step 3 'Test the crates' success)]"
run_json failure 1

go 'zero steps' yes "$(job 1 linux failure '[]')"
check 'zero steps: summary line' "$(has 'rerun-infra: run 42 (CI) | linux | GitHub Actions 7 | ubuntu-latest | queue 12s | infra: ran zero steps')"

go 'no failed step (lost runner)' yes "$(job 1 linux failure "[$(step 1 'Set up job' success),$(step 2 'Test the crates' cancelled)]")"
check 'lost runner: reason' "$(has 'no step failed')"

go 'cancelled job, no failed step' yes "$(job 1 linux cancelled "[$(step 1 'Set up job' success),$(step 2 'Test the crates' cancelled)]")"

NOTES='[{"message":"The runner has received a shutdown signal."}]'
go 'shutdown annotation' yes "$(job 1 linux failure "[$(step 1 'Set up job' success),$(step 2 'Test the crates' failure)]")"
check 'shutdown annotation: reason' "$(has 'runner annotation: runner has received a shutdown signal')"

JOBLOG='curl: (28) Connection timed out after 30000 milliseconds'
go 'setup step with a network error' yes "$(job 1 linux failure "[$(step 1 'Set up job' success),$(step 2 'Run actions/checkout@abc # v7' failure)]")"
check 'setup network: reason' "$(has 'setup step failed with a network error: timed out')"

JOBLOG='error: toolchain not found'
go 'setup step failing for another reason' no "$(job 1 linux failure "[$(step 2 'Run ./.github/actions/rust-toolchain' failure)]")"
check 'setup other: refusal' "$(has 'not infra: setup step failed without a network error')"

JOBLOG='Connection timed out in a test'
go 'test step with a network-shaped error' no "$(job 1 linux failure "[$(step 1 'Set up job' success),$(step 2 'Test the crates' failure)]")"
check 'test step: refusal' "$(has "not infra: step 'Test the crates' failed, not a setup step")"
check 'test step: verdict' "$(has 'real failure, not rerun')"

JOBLOG='Connection timed out'
go 'setup network failure beside a test failure' no \
  "$(job 1 linux failure "[$(step 1 'Run actions/checkout@abc' failure)]")" \
  "$(job 2 fmt failure "[$(step 1 'cargo fmt' failure)]")"
check 'mixed: the infra job is still described' "$(has '| linux |')"

go 'ci-ok after an infra job' yes \
  "$(job 1 linux failure '[]')" \
  "$(job 2 ci-ok failure "[$(step 1 'Set up job' success),$(step 2 'Fail when a job failed' failure)]")"
check 'ci-ok: line' "$(has '| ci-ok |')"
check 'ci-ok: reason' "$(has "every job it needs that failed was the runner's")"

go 'ci-ok after a real failure' no \
  "$(job 1 linux failure "[$(step 1 'Test the crates' failure)]")" \
  "$(job 2 ci-ok failure "[$(step 1 'Fail when a job failed' failure)]")"
check 'ci-ok real: line' "$(has 'not infra: a job it needs failed for real')"

go 'ci-ok alone with a failed step of its own' no \
  "$(job 2 ci-ok failure "[$(step 1 'Fail when a job failed' failure)]")"

go 'passed jobs are ignored' yes \
  "$(job 1 fmt success "$ok_steps")" \
  "$(job 2 linux failure '[]')"
check 'passed job: not listed' "$(hasnt '| fmt |')"

run_json failure 2
go 'second attempt' no "$(job 1 linux failure '[]')"
check 'second attempt: says so' "$(has 'already rerun once')"

run_json cancelled 1
go 'cancelled run' no "$(job 1 linux cancelled '[]')"

run_json failure 1
go 'run with no failed job' no "$(job 1 linux success "$ok_steps")"

# dry run, and the rerun call itself
printf '{"jobs":[%s]}\n' "$(job 1 linux failure '[]')" >"$work/jobs.json"
: >"$work/log"
FAKE_LOG="$work/log" FAKE_JOBS="$work/jobs.json" FAKE_RUN="$work/run.json" FAKE_NOTES="$work/notes.json" FAKE_JOBLOG="$work/joblog.txt" \
  PATH="$bin:$PATH" GITHUB_REPOSITORY=o/r RERUN_RUN_ID=42 RERUN_DRY_RUN=1 bash "$here/rerun-infra.sh" >"$work/out" 2>&1
check 'dry run: no rerun' "$(grep -q 'rerun-failed-jobs' "$work/log" && echo no || echo ok)"
check 'dry run: says so' "$(has 'dry run, would rerun')"
FAKE_LOG="$work/log" FAKE_JOBS="$work/jobs.json" FAKE_RUN="$work/run.json" FAKE_NOTES="$work/notes.json" FAKE_JOBLOG="$work/joblog.txt" \
  PATH="$bin:$PATH" GITHUB_REPOSITORY=o/r RERUN_RUN_ID=42 bash "$here/rerun-infra.sh" >"$work/out" 2>&1
check 'rerun posts to the run' "$(grep -q 'api -X POST /repos/o/r/actions/runs/42/rerun-failed-jobs' "$work/log" && echo ok || echo no)"

# a bad run id is refused before any API call
: >"$work/log"
PATH="$bin:$PATH" FAKE_LOG="$work/log" GITHUB_REPOSITORY=o/r RERUN_RUN_ID='4;2' bash "$here/rerun-infra.sh" >"$work/out" 2>&1
rc=$?
check 'bad run id: refused before any call' "$([ $rc != 0 ] && [ ! -s "$work/log" ] && echo ok || echo no)"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo 'all passed'
