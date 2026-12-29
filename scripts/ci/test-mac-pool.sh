#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/mac-pool-routing.sh, scripts/ci/mac-queue-wait.sh and
# scripts/ci/self-hosted-mac.sh against stub gh, timeout, clock, sleep and xcrun (jq is the real
# one), plus checks of how ci.yml and the actions wire them, so they run on any host
# with bash and jq:
#
#   bash scripts/ci/test-mac-pool.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
command -v jq >/dev/null 2>&1 || {
  echo "test-mac-pool: jq is not installed" >&2
  exit 1
}
work=$(mktemp -d "${TMPDIR:-/tmp}/test-mac-pool.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

# gh prints $FAKE_GH_RESPONSE (a file) and logs its arguments and token, or fails when
# FAKE_GH_FAIL is set. timeout drops its options and duration and runs the rest. The clock reads
# $work/now and sleep advances it, so a wait's minutes pass at once.
bin="$work/bin"
mkdir -p "$bin"
cat >"$bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s token=%s\n' "$*" "${GH_TOKEN:-}" >>"$FAKE_GH_LOG"
[ -z "${FAKE_GH_FAIL:-}" ] || exit 1
# The router's queue count: a workflow's runs from $FAKE_GH_RUNS, a run's latest jobs from
# $FAKE_GH_JOBS_DIR/<run id>.json (FAKE_GH_QUEUE_FAIL fails both).
case "$*" in
  *"/actions/workflows/"*"/runs?"*)
    [ -z "${FAKE_GH_QUEUE_FAIL:-}" ] || exit 1
    # Like GitHub: a status=<s> parameter keeps that status's runs, no parameter keeps all.
    st=$(sed -n 's/.*[?&]status=\([a-z_]*\).*/\1/p' <<<"$*")
    jq -c --arg st "$st" '.workflow_runs |= (map(select($st == "" or .status == $st)) | .[:30])' "$FAKE_GH_RUNS" ;;
  *"/jobs?filter=latest"*)
    [ -z "${FAKE_GH_QUEUE_FAIL:-}" ] || exit 1
    args="$*"
    id=${args#*/actions/runs/}
    cat "$FAKE_GH_JOBS_DIR/${id%%/*}.json" ;;
  *) cat "$FAKE_GH_RESPONSE" ;;
esac
EOF
cat >"$bin/timeout" <<'EOF'
#!/usr/bin/env bash
while [[ $1 == -* ]]; do shift; done
shift
exec "$@"
EOF
cat >"$bin/xcrun" <<'EOF'
#!/usr/bin/env bash
echo 'Xcode 99.0'
EOF
cat >"$bin/fake-date" <<'EOF'
#!/usr/bin/env bash
cat "$FAKE_NOW"
EOF
cat >"$bin/cargo-nextest" <<'EOF'
#!/usr/bin/env bash
[ -z "${FAKE_NEXTEST_FAILS:-}" ] || exit 1
printf 'cargo-nextest 0.9.152 (26ebeda79 2026-11-13)\nrelease: 0.9.152\n'
EOF
chmod +x "$bin"/*
export PATH="$bin:$PATH" FAKE_GH_LOG="$work/gh.log" FAKE_NOW="$work/now"

# --- mac-pool-routing.sh ---

runner() { # name status busy label...
  local name=$1 status=$2 busy=$3
  shift 3
  local labels
  labels=$(printf '{"name":"%s"},' self-hosted macOS ARM64 "$@")
  printf '{"name":"%s","status":"%s","busy":%s,"labels":[%s]}' "$name" "$status" "$busy" "${labels%,}"
}
runners() { # runner json...
  local IFS=,
  printf '{"total_count":%d,"runners":[%s]}\n' "$#" "$*" >"$work/runners.json"
}

# route [VAR=value...]: runs the router with every input set for an eligible, enabled run with
# the token set; arguments override them. Output in $out, the GITHUB_OUTPUT file in
# $work/output, the summary in $work/summary.
route() {
  rm -f "$work/output" "$work/summary" "$FAKE_GH_LOG"
  out=$(env SIMEE_MAC_POOL_ENABLED=true ELIGIBLE=true \
    SIMEE_MAC_RUNNER_READ_TOKEN=secret GITHUB_REPOSITORY=auto-mobile-oss/simee \
    GITHUB_OUTPUT="$work/output" GITHUB_STEP_SUMMARY="$work/summary" \
    FAKE_GH_RESPONSE="$work/runners.json" "$@" bash "$here/mac-pool-routing.sh" 2>&1)
  status=$?
}
routes() { # expected lint_test: what GITHUB_OUTPUT holds
  [ "$status" -eq 0 ] && [ "$(cat "$work/output")" = "lint_test=$1" ]
}
all_hosted() { routes hosted; }

runners "$(runner simee-mac-1 online false simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
route
check "two idle runners: lint-test self-hosted" "$(is routes self-hosted)"
check "the runners are listed with the token" "$(is grep -q 'api --paginate /repos/auto-mobile-oss/simee/actions/runners?per_page=100 token=secret' "$FAKE_GH_LOG")"
# shellcheck disable=SC2016 # the backticks are Markdown, matched literally
check "the summary has lint-test's row" "$(is grep -qF '| `lint-test` | self-hosted |' "$work/summary")"

runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
route
check "one idle runner: lint-test self-hosted" "$(is routes self-hosted)"

runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 offline false simee-mac)"
route
check "busy and offline runners take nothing" "$(is all_hosted)"

runners "$(runner mac-small-2 online false automobile-mac)" "$(runner simee-mac-1 online false simee-mac-other)"
route
check "only runners carrying exactly simee-mac count" "$(is all_hosted)"

runners "$(runner simee-mac-1 online false simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
route SIMEE_MAC_POOL_ENABLED=
check "the variable unset: all hosted" "$(is all_hosted)"
check "the variable unset: no API call" "$(is test ! -e "$FAKE_GH_LOG")"
route SIMEE_MAC_POOL_ENABLED=false
check "the variable false: all hosted" "$(is all_hosted)"
route ELIGIBLE=false
check "an ineligible run (a push, a fork, another author) is hosted" "$(is all_hosted)"
check "an ineligible run makes no API call" "$(is test ! -e "$FAKE_GH_LOG")"
check "an ineligible run says why" "$(is grep -q "same-repository pull requests" "$work/summary")"

route SIMEE_MAC_RUNNER_READ_TOKEN=
check "no token: all hosted (a sleeping Mac can't hold the run)" "$(is all_hosted)"
check "no token: no API call" "$(is test ! -e "$FAKE_GH_LOG")"
check "no token: the summary says why" "$(is grep -q 'no SIMEE_MAC_RUNNER_READ_TOKEN' "$work/summary")"

route FAKE_GH_FAIL=1
check "a failed API call sends all hosted" "$(is all_hosted)"
check "a failed API call warns" "$(is grep -q '^::warning title=Mac pool routing::Listing the runners failed' <<<"$out")"
echo 'not json' >"$work/runners.json"
route
check "an unreadable answer sends all hosted" "$(is all_hosted)"
echo '{"runners":[{"name":"x","status":"online","labels":[{"name":"simee-mac"}]}]}' >"$work/runners.json"
route
check "a runner without busy is unreadable: all hosted" "$(is all_hosted)"
runners "$(runner simee-mac-1 online false simee-mac)"
route MAC_POOL_ROUTING_TIMEOUT_SECONDS=soon
check "a bad timeout sends all hosted" "$(is all_hosted)"

# Two pages, the idle runner on the second (gh --paginate prints one object per page).
{
  printf '{"runners":[%s]}\n' "$(runner simee-mac-1 online true simee-mac)"
  printf '{"runners":[%s]}\n' "$(runner simee-mac-2 online false simee-mac)"
} >"$work/runners.json"
route
check "runners on every page are counted" "$(is routes self-hosted)"

# Every online runner busy: wait for one while few jobs already do (MAC_QUEUE_READ_TOKEN).
mkdir -p "$work/queue"
qjob() { # status label...
  local status=$1 labels
  shift
  labels=$(printf '"%s",' "$@")
  printf '{"name":"j","status":"%s","labels":[%s]}' "$status" "${labels%,}"
}
qruns() { # run id[:status]... (in_progress unless given)
  local ids=() id
  for id in "$@"; do ids+=("{\"id\":${id%%:*},\"status\":\"$([[ $id == *:* ]] && echo "${id#*:}" || echo in_progress)\"}"); done
  local IFS=,
  printf '{"workflow_runs":[%s]}\n' "${ids[*]}" >"$work/queue/runs.json"
}
qjobs() { # run id, job json...
  local id=$1
  shift
  local IFS=,
  printf '{"jobs":[%s]}\n' "$*" >"$work/queue/$id.json"
}
queue() { route MAC_QUEUE_READ_TOKEN=run-token GITHUB_RUN_ID=7 FAKE_GH_RUNS="$work/queue/runs.json" FAKE_GH_JOBS_DIR="$work/queue" "$@"; }

runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 online true simee-mac)"
qruns 1 2 7
qjobs 1 "$(qjob in_progress self-hosted simee-mac)" "$(qjob queued ubuntu-latest)"
qjobs 2 "$(qjob queued self-hosted simee-mac)" "$(qjob queued macos-26)"
qjobs 7 "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
queue
check "both busy, 1 job waiting: lint-test waits for the Mac" "$(is routes self-hosted)"
check "the runs are listed with the run's token, not the runner secret" "$(is grep -q 'actions/workflows/ci.yml/runs?status=queued&event=pull_request&per_page=30 token=run-token' "$FAKE_GH_LOG")"
check "this run's own jobs are not counted" "$(is test -z "$(grep 'actions/runs/7/jobs' "$FAKE_GH_LOG")")"
check "the summary says how many wait" "$(is grep -q '1 job(s) already waiting for one (at most 9 wait' "$work/summary")"

# GitHub reports a run with a queued job as `queued`, so the count reads those too, and skips
# completed runs (#3952). Run 6 is the one in_progress run: the old status filter saw only it.
qruns 1:queued 2:queued 3:queued 4:queued 5:queued 6 7
for r in 1 2 3 4 5; do
  qjobs "$r" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
done
qjobs 6 "$(qjob queued self-hosted simee-mac)"
queue
check "queued runs are counted: 11 waiting, hosted" "$(is routes hosted)"
qruns 1:completed 2:completed 3:completed 4:completed 5:completed 6:queued 7
queue
check "completed runs are not counted: 1 waiting, the Mac" "$(is routes self-hosted)"
check "the summary counts only the unfinished run's jobs" "$(is grep -q '1 job(s) already waiting for one' "$work/summary")"
# The busy hour: 30 newer completed runs push the queued ones out of the newest 30 of any status.
# The fake lists newest first and cuts a listing at per_page, like GitHub.
completed=()
for ((r = 101; r <= 129; r++)); do completed+=("$r:completed"); done
qruns 6 "${completed[@]}" 1:queued 2:queued 3:queued 4:queued 5:queued 7
queue
check "queued runs older than 30 completed ones still count: hosted" "$(is routes hosted)"
qruns 1 2 7
qjobs 1 "$(qjob in_progress self-hosted simee-mac)" "$(qjob queued ubuntu-latest)"
qjobs 2 "$(qjob queued self-hosted simee-mac)" "$(qjob queued macos-26)"

# A short queue on a busy Mac is still faster than 38 minutes hosted: 4 / 2 * 7.5 + 7.5 = 22.5.
qjobs 1 "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
qjobs 2 "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
queue
check "both busy, 4 jobs waiting (22.5 min): still the Mac" "$(is routes self-hosted)"

for r in 1 2; do
  qjobs "$r" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
done
queue
check "both busy, 8 waiting (8 / 2 * 7.5 + 7.5 = 37.5 min): the Mac" "$(is routes self-hosted)"
qjobs 2 "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
queue
check "both busy, 9 waiting (41.25 min): hosted" "$(is routes hosted)"

# A very long queue: 12 waiting on two runners, (12 / 2 + 1) * 7.5 = 52 min >= 38.
for r in 1 2 7; do
  qjobs "$r" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
done
qruns 1 2 3 7
qjobs 3 "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
queue
check "both busy, a very long queue (over 38 min): hosted" "$(is routes hosted)"
check "it stops counting at the limit" "$(is test "$(grep -c '/jobs?filter=latest' "$FAKE_GH_LOG")" = 3)"
runners "$(runner simee-mac-1 online true simee-mac)"
queue
check "one busy runner, 10 waiting: hosted" "$(is routes hosted)"
qruns 1 7
qjobs 1 "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
queue
check "one busy runner, 4 waiting (4 * 7.5 + 7.5 = 37.5 min): the Mac" "$(is routes self-hosted)"
qjobs 1 "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"
queue
check "one busy runner, 5 waiting (45 min): hosted" "$(is routes hosted)"
queue MAC_POOL_JOB_MINUTES=2
check "a faster job time waits longer" "$(is routes self-hosted)"
queue MAC_POOL_JOB_MINUTES=38
check "a job time at the hosted time never waits" "$(is routes hosted)"
check "a job time at the hosted time counts nothing" "$(is test -z "$(grep 'workflows/ci.yml/runs' "$FAKE_GH_LOG")")"
queue MAC_POOL_HOSTED_MINUTES=60
check "a longer hosted time waits longer" "$(is routes self-hosted)"
queue MAC_POOL_JOB_MINUTES=many
check "a bad job time sends all hosted" "$(is all_hosted)"
queue MAC_POOL_HOSTED_MINUTES=
check "a bad hosted time sends all hosted" "$(is all_hosted)"
runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 online true simee-mac)"
qruns 1 2 7
qjobs 1 "$(qjob in_progress self-hosted simee-mac)"
qjobs 2 "$(qjob queued self-hosted simee-mac)" "$(qjob queued macos-26)"
qjobs 7 "$(qjob queued self-hosted simee-mac)" "$(qjob queued self-hosted simee-mac)"

qjobs 1 "$(qjob in_progress self-hosted simee-mac)"
queue MAC_QUEUE_READ_TOKEN=
check "no queue token: a busy pool is hosted" "$(is routes hosted)"
queue FAKE_GH_QUEUE_FAIL=1
check "a failed count sends hosted" "$(is routes hosted)"
check "a failed count warns" "$(is grep -q '^::warning title=Mac pool routing::Counting the jobs waiting' <<<"$out")"
echo 'garbage' >"$work/queue/2.json"
queue
check "an unreadable jobs answer sends hosted" "$(is routes hosted)"
qjobs 2 "$(qjob queued self-hosted simee-mac)"

runners "$(runner simee-mac-1 offline false simee-mac)" "$(runner simee-mac-2 offline false simee-mac)"
queue
check "no runner online: hosted, never waits on a sleeping Mac" "$(is routes hosted)"
check "no runner online: nothing counted" "$(is test -z "$(grep 'workflows/ci.yml/runs' "$FAKE_GH_LOG")")"

runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
queue
check "an idle runner: self-hosted with nothing counted" "$(is test "$(routes self-hosted && echo y)" = y -a -z "$(grep 'workflows/ci.yml/runs' "$FAKE_GH_LOG")")"

# --- mac-queue-wait.sh ---

# The clock starts at 2026-11-29T10:00:00Z (1795946400).
t0=1795946400
job() { # name status created-at started-at label...  (started-at "-" for none)
  local name=$1 status=$2 created=$3 started=$4
  shift 4
  local labels st=null
  labels=$(printf '"%s",' "$@")
  [ "$started" = - ] || st="\"$started\""
  printf '{"id":1,"name":"%s","status":"%s","created_at":"%s","started_at":%s,"labels":[%s]}' "$name" "$status" "$created" "$st" "${labels%,}"
}
jobs_page() {
  local IFS=,
  printf '{"total_count":%d,"jobs":[%s]}\n' "$#" "$*" >"$work/jobs.json"
}
watch() {
  echo "$t0" >"$FAKE_NOW"
  rm -f "$work/summary" "$FAKE_GH_LOG"
  out=$(env GH_TOKEN=t GITHUB_REPOSITORY=auto-mobile-oss/simee GITHUB_RUN_ID=42 GITHUB_RUN_ATTEMPT=2 \
    GITHUB_STEP_SUMMARY="$work/summary" FAKE_GH_RESPONSE="$work/jobs.json" \
    MAC_QUEUE_NOW_CMD=fake-date "$@" bash "$here/mac-queue-wait.sh" 2>&1)
  status=$?
}

jobs_page "$(job lint-test completed 2026-11-29T09:40:00Z 2026-11-29T10:00:30Z self-hosted simee-mac)" "$(job fmt completed 2026-11-29T09:00:00Z 2026-11-29T09:30:00Z ubuntu-latest)"
watch
check "a job that waited 20.5 minutes is reported" "$(is grep -q '^::warning title=Self-hosted Mac queue::lint-test (self-hosted, simee-mac) waited 20 min 30 s for a runner' <<<"$out")"
check "the wait goes to the summary" "$(is grep -q 'lint-test (self-hosted, simee-mac) waited 20 min 30 s' "$work/summary")"
check "a hosted job's wait is not reported" "$(is test -z "$(grep 'fmt' <<<"$out")")"
check "a report still exits 0 (advisory)" "$(is test "$status" -eq 0)"
check "it reads this run attempt's jobs, once" "$(is test "$(grep -c 'actions/runs/42/attempts/2/jobs' "$FAKE_GH_LOG")" = 1)"

jobs_page "$(job lint-test completed 2026-11-29T09:58:00Z 2026-11-29T09:59:00Z self-hosted simee-mac)"
watch
check "a short wait is stated, not warned" "$(is test -z "$(grep '::warning' <<<"$out")" -a -n "$(grep 'waited 1 min 0 s' "$work/summary")")"
watch MAC_QUEUE_STUCK_SECONDS=60
check "a lower threshold warns on the same wait" "$(is grep -q '^::warning' <<<"$out")"

jobs_page "$(job lint-test queued 2026-11-29T09:40:00Z - self-hosted simee-mac)"
watch
check "a job still queued counts its wait so far" "$(is test -n "$(grep 'waited 20 min 0 s' <<<"$out")" -a -n "$(grep '::warning' <<<"$out")")"

jobs_page "$(job lint-test skipped 2026-11-29T09:40:00Z - self-hosted simee-mac)"
watch
check "a job that never started has no wait to report" "$(is test "$status" -eq 0 -a -z "$out")"

echo 'garbage' >"$work/jobs.json"
watch
check "an unreadable answer warns and exits 0" "$(is test "$status" -eq 0 -a -n "$(grep 'not checked' <<<"$out")")"
watch GH_TOKEN=
check "no token: warns, exits 0" "$(is test "$status" -eq 0 -a -n "$(grep 'not checked' <<<"$out")")"
watch MAC_QUEUE_STUCK_SECONDS=0
check "a bad threshold: warns, exits 0" "$(is test "$status" -eq 0 -a -n "$(grep 'not checked' <<<"$out")")"

jobs_page "$(job 'evil %0A::error::x' completed 2026-11-29T09:00:00Z 2026-11-29T09:59:00Z self-hosted simee-mac)"
watch
check "a job name can't inject a workflow command" "$(is grep -q 'evil %250A::error::x' <<<"$out")"

# --- mac-runner-lost.sh ---

rjob() { # name conclusion runner labels-json steps-json
  printf '{"id":1,"name":"%s","status":"completed","conclusion":"%s","runner_name":"%s","labels":%s,"steps":%s}' "$1" "$2" "$3" "$4" "$5"
}
mac_labels='["self-hosted","simee-mac"]'
ok_steps='[{"name":"a","conclusion":"success"},{"name":"b","conclusion":"cancelled"}]'
failed_steps='[{"name":"a","conclusion":"success"},{"name":"b","conclusion":"failure"}]'
lost() {
  rm -f "$work/summary" "$FAKE_GH_LOG"
  out=$(env GH_TOKEN=t GITHUB_REPOSITORY=auto-mobile-oss/simee GITHUB_RUN_ID=42 GITHUB_RUN_ATTEMPT=2 \
    GITHUB_STEP_SUMMARY="$work/summary" FAKE_GH_RESPONSE="$work/jobs.json" "$@" bash "$here/mac-runner-lost.sh" 2>&1)
  status=$?
}
page() {
  local IFS=,
  printf '{"total_count":%d,"jobs":[%s]}\n' "$#" "$*" >"$work/jobs.json"
}

page "$(rjob lint-test failure simee-mac-1 "$mac_labels" "$ok_steps")" "$(rjob fmt success GitHub-Actions-1 '["ubuntu-latest"]' "$ok_steps")"
lost
check "a Mac job that failed with no failed step is reported" "$(is grep -q '^::warning title=Self-hosted Mac runner::lint-test on simee-mac-1 ended failure with no failed step' <<<"$out")"
check "the report goes to the summary and exits 0" "$(is test "$status" -eq 0 -a "$(grep -c 'lint-test on simee-mac-1' "$work/summary")" = 1)"
check "it reads this run attempt's jobs" "$(is grep -q 'actions/runs/42/attempts/2/jobs' "$FAKE_GH_LOG")"

page "$(rjob emu-desktop cancelled simee-mac-2 "$mac_labels" "$ok_steps")" "$(rjob fmt success GitHub-Actions-1 '["ubuntu-latest"]' "$ok_steps")"
lost
check "a cancelled Mac job in a run nobody cancelled is reported" "$(is grep -q 'emu-desktop on simee-mac-2 ended cancelled' <<<"$out")"

page "$(rjob emu-desktop cancelled simee-mac-2 "$mac_labels" "$ok_steps")" "$(rjob fmt cancelled GitHub-Actions-1 '["ubuntu-latest"]' "$ok_steps")"
lost
check "a cancelled run (a hosted job cancelled too) reports nothing" "$(is test "$status" -eq 0 -a -z "$(grep '::warning' <<<"$out")")"

page "$(rjob lint-test failure simee-mac-1 "$mac_labels" "$failed_steps")" "$(rjob emu-desktop success simee-mac-2 "$mac_labels" "$ok_steps")"
lost
check "a real step failure and a success report nothing" "$(is test "$status" -eq 0 -a -z "$(grep '::warning' <<<"$out")")"

page "$(rjob lint-test failure other-runner '["self-hosted","kvm-arm64"]' '["self-hosted","kvm-arm64"]' "$ok_steps")"
lost
check "another self-hosted runner's job is not reported" "$(is test -z "$(grep '::warning' <<<"$out")")"

echo 'garbage' >"$work/jobs.json"
lost
check "an unreadable answer warns and exits 0" "$(is test "$status" -eq 0 -a -n "$(grep 'not checked' <<<"$out")")"
lost GH_TOKEN=
check "no token: warns, exits 0" "$(is test "$status" -eq 0 -a -n "$(grep 'not checked' <<<"$out")")"
FAKE_GH_FAIL=1 lost
check "a failed API call warns, exits 0" "$(is test "$status" -eq 0 -a -n "$(grep 'not checked' <<<"$out")")"

page "$(rjob 'evil %0A::error::x' failure simee-mac-1 "$mac_labels" "$ok_steps")"
lost
check "a job name can't inject a workflow command" "$(is grep -q 'evil %250A::error::x' <<<"$out")"

# --- self-hosted-mac.sh ---

shm="$here/self-hosted-mac.sh"
# mac [VAR=value...] phase args...: runs it as the owner's eligible pull request would, in a fake
# runner whose workspace is $work/runner-work; GITHUB_ENV is $work/env.
# The ref is set here too: CI runs this test on a push to main, whose own GITHUB_REF would leak in.
mac() {
  local vars=()
  while [[ ${1:-} == *=* ]]; do
    vars+=("$1")
    shift
  done
  rm -f "$work/env"
  out=$(env GITHUB_EVENT_NAME=pull_request GITHUB_REF=refs/pull/1/merge GITHUB_REPOSITORY=auto-mobile-oss/simee HEAD_REPO=auto-mobile-oss/simee \
    PR_AUTHOR=kaeawc GITHUB_ACTOR=kaeawc GITHUB_TRIGGERING_ACTOR=kaeawc GITHUB_JOB=lint-test \
    GITHUB_ENV="$work/env" RUNNER_NAME=simee-mac-1 RUNNER_TEMP="$work/runner-temp" RUNNER_ARCH=ARM64 \
    RUNNER_WORKSPACE="$work/runner-work" \
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer RUSTUP_HOME="$work/rustup" \
    ${vars[@]+"${vars[@]}"} bash "$shm" "$@" 2>&1)
  status=$?
}
mkdir -p "$work/runner-temp"

mac FAKE_NEXTEST_FAILS=1 setup
check "setup: without a cargo-nextest that runs, the job goes on and downloads one" "$([ "$status" = 0 ] && is grep -qx 'SIMEE_MAC_NEXTEST=cargo-nextest@' "$work/env")"
mac setup
check "setup: the owner's same-repository pull request is accepted" "$(is test "$status" -eq 0)"
check "setup: the target dir is the runner's, per job" "$(is grep -qx "CARGO_TARGET_DIR=$work/runner-work/simee-ci.noindex/target/lint-test" "$work/env")"
check "setup: incremental compilation stays off, as the workflows say" "$(grep -q CARGO_INCREMENTAL "$work/env" || echo ok)"
check "setup: TMPDIR is short, for sockets under it" "$(is grep -qx "TMPDIR=$work/runner-temp/t" "$work/env")"
check "setup: sign-run stamps live in the runner's directory, not the job's TMPDIR" "$(is grep -qx "SIGN_RUN_STAMPS=$work/runner-work/simee-ci.noindex/sign-run-stamps" "$work/env")"
check "setup: names the Mac's own cargo-nextest" "$(is grep -qx 'SIMEE_MAC_NEXTEST=cargo-nextest@0.9.152' "$work/env")"
nextest_ifs=$(grep -hoE "SIMEE_MAC_NEXTEST != '[^']*'" "$here/../../.github/workflows/ci.yml" "$here/../../.github/workflows/post-merge-mac.yml" | sort | uniq -c | sed 's/^ *//')
check "both Mac workflows skip the download for one version, the pinned one" "$(is test "$nextest_ifs" = "2 SIMEE_MAC_NEXTEST != 'cargo-nextest@$(sed -n 's/^NEXTEST_V=//p' "$here/../../scripts/cloud-env-setup.sh")'")"
check "setup: HOME moves under RUNNER_TEMP" "$(is grep -qx "HOME=$work/runner-temp/simee-job/home" "$work/env")"
check "setup: rustup is read, never auto-installed into" "$(is grep -qx 'RUSTUP_AUTO_INSTALL=0' "$work/env")"
check "setup: Xcode is pinned for the job" "$(is grep -qx 'DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer' "$work/env")"
for refused in GITHUB_EVENT_NAME=push HEAD_REPO=someone/simee PR_AUTHOR=someone GITHUB_REPOSITORY=someone/simee \
  GITHUB_ACTOR=someone GITHUB_TRIGGERING_ACTOR=someone; do
  mac "$refused" setup
  check "setup: refuses $refused" "$(is test "$status" -ne 0 -a ! -e "$work/env")"
done

mac GITHUB_EVENT_NAME=schedule HEAD_REPO= PR_AUTHOR= GITHUB_ACTOR=someone GITHUB_TRIGGERING_ACTOR=someone setup
check "setup: the nightly run on this repository is accepted" "$(is test "$status" -eq 0)"
mac GITHUB_EVENT_NAME=schedule GITHUB_REPOSITORY=someone/simee setup
check "setup: refuses a nightly run on another repository" "$(is test "$status" -ne 0)"

mac GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main HEAD_REPO= PR_AUTHOR= GITHUB_ACTOR=someone GITHUB_TRIGGERING_ACTOR=someone setup
check "setup: a push to main on this repository is accepted (post-merge-mac.yml)" "$(is test "$status" -eq 0)"
mac GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/main GITHUB_REPOSITORY=someone/simee setup
check "setup: refuses a push to main of another repository" "$(is test "$status" -ne 0)"
mac GITHUB_EVENT_NAME=push GITHUB_REF=refs/heads/work setup
check "setup: refuses a push to another branch" "$(is test "$status" -ne 0)"
mac GITHUB_EVENT_NAME=push GITHUB_REF=refs/pull/1/merge setup
check "setup: refuses a push to a pull request ref" "$(is test "$status" -ne 0)"
mac GITHUB_EVENT_NAME=workflow_dispatch GITHUB_REF=refs/heads/main setup
check "setup: refuses a dispatch even on main" "$(is test "$status" -ne 0)"

kept="$work/runner-work/simee-ci.noindex/target/lint-test/release/kept"
stale="$work/runner-work/simee-ci.noindex/target/lint-test/doc/trait.impl/core/marker/trait.Send.js"
mkdir -p "$(dirname "$kept")" "$(dirname "$stale")"
: >"$kept"
printf 'truncated' >"$stale"
mac setup
check "setup: the job's rustdoc output starts fresh (#1507)" "$(is test "$status" -eq 0 -a ! -e "$work/runner-work/simee-ci.noindex/target/lint-test/doc")"
check "setup: the rest of the target dir is kept" "$(is test -f "$kept")"
mac GITHUB_JOB=../lint-test setup
check "setup: refuses a job id that isn't a plain name" "$(is test "$status" -ne 0 -a -f "$kept")"

head -c 8192 /dev/zero >"$work/runner-work/simee-ci.noindex/target/lint-test/blob"
mac SIMEE_CI_TARGET_MAX_GB=0 setup
check "setup: a runner directory over its cap is emptied" "$(is test ! -e "$work/runner-work/simee-ci.noindex/target/lint-test/blob" -a -d "$work/runner-work/simee-ci.noindex/cargo-home")"
# What always goes: incremental/, and all but the newest copy of each test program. Then, over the cap, everything.
ci="$work/runner-work/simee-ci.noindex/target/lint-test/ci"
inc="$ci/incremental" other="$ci/deps/libfoo-0123456789abcdef.rlib"
fill() { head -c "$2" /dev/zero >"$1"; }
fill_target() { # the library's size in bytes
  rm -rf "$work/runner-work/simee-ci.noindex/target"
  mkdir -p "$inc/entry" "$ci/deps" "$ci/examples"
  fill "$inc/entry/blob" 8192
  fill "$other" "$1"
  fill "$ci/deps/libfoo-aaaaaaaaaaaaaaaa.rlib" 8
  for f in deps/foo-0123456789abcdef deps/foo-aaaaaaaaaaaaaaaa deps/foo_bar-0123456789abcdef examples/foo-0123456789abcdef; do
    fill "$ci/$f" 8
    chmod +x "$ci/$f"
  done
  touch -t 202001010000 "$ci/deps/foo-aaaaaaaaaaaaaaaa" "$ci/deps/libfoo-aaaaaaaaaaaaaaaa.rlib"
}
fill_target 8192
mac SIMEE_CI_TARGET_MAX_KB=128 setup
check "setup: incremental/ always goes" "$(is test "$status" -eq 0 -a ! -e "$inc")"
check "setup: the older copy of a test program goes" "$(is test ! -e "$ci/deps/foo-aaaaaaaaaaaaaaaa")"
check "setup: the newest of each name stays" "$(is test -f "$ci/deps/foo-0123456789abcdef" -a -f "$ci/deps/foo_bar-0123456789abcdef" -a -f "$ci/examples/foo-0123456789abcdef")"
check "setup: every library stays" "$(is test -f "$other" -a -f "$ci/deps/libfoo-aaaaaaaaaaaaaaaa.rlib")"
check "setup: under the cap, the directory is not emptied" "$(is test -z "$(grep 'emptying it' <<<"$out")")"
fill_target 262144
mac SIMEE_CI_TARGET_MAX_KB=128 setup
check "setup: still over the cap, the whole directory is emptied" "$(is test "$status" -eq 0 -a ! -e "$other" -a -n "$(grep 'emptying it' <<<"$out")")"
# A symlinked target/<job> (or ci) pointing outside must not be followed by either removal step.
outside="$work/outside-target"
rm -rf "$outside" "$work/runner-work/simee-ci.noindex/target"
mkdir -p "$outside/ci/incremental/stale" "$work/runner-work/simee-ci.noindex/target"
fill "$outside/ci/incremental/stale/blob" 262144
mkdir -p "$outside/ci/deps"
for f in foo-0123456789abcdef foo-aaaaaaaaaaaaaaaa; do
  fill "$outside/ci/deps/$f" 8
  chmod +x "$outside/ci/deps/$f"
done
ln -s "$outside" "$work/runner-work/simee-ci.noindex/target/lint-test"
fill "$work/runner-work/simee-ci.noindex/cargo-home/big" 262144
mac SIMEE_CI_TARGET_MAX_KB=128 setup
outside_whole() { is test -f "$outside/ci/incremental/stale/blob" -a -f "$outside/ci/deps/foo-0123456789abcdef" -a -f "$outside/ci/deps/foo-aaaaaaaaaaaaaaaa"; }
check "setup: a symlinked target/<job> is not followed by the cleanup" "$(outside_whole)"
rm -rf "$work/runner-work/simee-ci.noindex/target/lint-test"
mkdir -p "$work/runner-work/simee-ci.noindex/target/lint-test"
ln -s "$outside/ci" "$work/runner-work/simee-ci.noindex/target/lint-test/ci"
mac SIMEE_CI_TARGET_MAX_KB=128 setup
check "setup: a symlinked ci dir is not followed either" "$(outside_whole)"
rm -rf "$ci"
mkdir -p "$ci"
ln -s "$outside/ci/deps" "$ci/deps"
mac setup
check "setup: nor a symlinked deps dir" "$(outside_whole)"
mac SIMEE_CI_TARGET_MAX_GB=lots setup
check "setup: a bad cap fails" "$(is test "$status" -ne 0)"

# A toolchain in a fake RUSTUP_HOME, checked against this checkout's rust-toolchain.toml.
root=$(cd "$here/../.." && pwd)
channel=$(sed -n 's/^channel *= *"\(.*\)"/\1/p' "$root/rust-toolchain.toml")
tc="$work/rustup/toolchains/$channel-aarch64-apple-darwin/lib/rustlib"
mkdir -p "$tc"
printf '%s\n' cargo-aarch64-apple-darwin clippy-preview-aarch64-apple-darwin \
  rustfmt-preview-aarch64-apple-darwin rustc-aarch64-apple-darwin >"$tc/components"
toolchain() {
  pushd "$root" >/dev/null || return
  mac "$@"
  popd >/dev/null || return
}
toolchain toolchain
check "toolchain: present with its components" "$(is test "$status" -eq 0)"
toolchain toolchain llvm-tools-preview
check "toolchain: a missing component fails and says how to add it" "$(is test "$status" -ne 0 -a -n "$(grep 'rustup component add --toolchain' <<<"$out")")"
printf '%s\n' llvm-tools-preview-aarch64-apple-darwin >>"$tc/components"
toolchain toolchain llvm-tools-preview
check "toolchain: an extra component that is there passes" "$(is test "$status" -eq 0)"
toolchain RUSTUP_HOME="$work/no-rustup" toolchain
check "toolchain: a missing toolchain fails and never installs" "$(is test "$status" -ne 0 -a ! -e "$work/no-rustup" -a -n "$(grep 'rustup toolchain install' <<<"$out")")"

# cleanup, called as the step does: from a script in RUNNER_TEMP.
runner_dir="$work/runner-work/simee-ci.noindex"
target="$runner_dir/target/lint-test"
mkdir -p "$work/runner-temp/simee-job/home" "$work/runner-temp/t" "$target"
printf '#!/usr/bin/env bash\nbash "%s" cleanup\n' "$shm" >"$work/runner-temp/step.sh"
cleanup_step() { # [VAR=value...]
  out=$(env RUNNER_TEMP="$work/runner-temp" RUNNER_WORKSPACE="$work/runner-work" \
    CARGO_TARGET_DIR="$target" "$@" bash "$work/runner-temp/step.sh" 2>&1)
  status=$?
}
cleanup_step
check "cleanup: nothing left running, no warning (its own shells are left out)" "$(is test "$status" -eq 0 -a -z "$(grep '::warning' <<<"$out")")"
check "cleanup: the job's home and temporary files are removed" "$(is test ! -e "$work/runner-temp/simee-job" -a ! -e "$work/runner-temp/t")"
printf '#!/usr/bin/env bash\nsleep 30\n' >"$target/left-behind.sh"
bash "$target/left-behind.sh" 2>/dev/null &
left=$!
sleep 1
cleanup_step
check "cleanup: a process started from the target dir is listed" "$(is test -n "$(grep '::warning' <<<"$out")")"
check "cleanup: it is listed, not signaled" "$(is kill -0 "$left")"
pkill -P "$left" 2>/dev/null
kill "$left" 2>/dev/null
wait "$left" 2>/dev/null
# The cap's rm -rf takes its path only from RUNNER_WORKSPACE, which a step can't rewrite.
victim="$work/victim"
mkdir -p "$victim" "$work/runner-temp/simee-job"
head -c 8192 /dev/zero >"$victim/blob"
cleanup_step SIMEE_CI_TARGET_MAX_GB=0 SIMEE_CI_RUNNER_ROOT="$victim" SIMEE_CI_TARGET_ROOT="$victim" \
  CARGO_TARGET_DIR="$victim" HOME="$victim"
check "cleanup: no variable a step sets can point the cap elsewhere" "$(is test -f "$victim/blob")"
mkdir -p "$target"
head -c 8192 /dev/zero >"$target/blob"
cleanup_step SIMEE_CI_TARGET_MAX_GB=0
check "cleanup: a job that grew the directory past its cap empties it" "$(is test ! -e "$runner_dir" -a -f "$victim/blob")"
ln -s "$victim" "$runner_dir"
cleanup_step SIMEE_CI_TARGET_MAX_GB=0
check "cleanup: a runner directory that is a link elsewhere is refused, not emptied" "$(is test "$status" -ne 0 -a -f "$victim/blob")"
rm -f "$runner_dir"
for bad in "runner-work" "$work/runner-work/../victim" "/"; do
  cleanup_step SIMEE_CI_TARGET_MAX_GB=0 RUNNER_WORKSPACE="$bad"
  check "cleanup: refuses RUNNER_WORKSPACE=$bad" "$(is test "$status" -ne 0 -a -f "$victim/blob")"
done

# --- how ci.yml and the actions wire them ---

ci="$root/.github/workflows/ci.yml"
# job NAME: one job's block of ci.yml, from its `  NAME:` line to the next job's.
job() { awk -v j="  $1:" '$0 == j { on = 1; print; next } on && /^  [a-z][a-z0-9-]*:$/ { exit } on' "$ci"; }
route_job=$(job mac-route | grep -v "^ *#") # the next job's leading comment is in the block
changes_job=$(job runner-scope)
# The eligibility expression: the route step's `if`, repeated in both `mac_*` outputs.
eligible=$(sed -n "s/^ *if: \(vars.SIMEE_MAC_POOL_ENABLED == 'true' .*\)$/\1/p" "$ci")
check "ci.yml: the route step has one eligibility expression" "$(is test "$(grep -c . <<<"$eligible")" = 1)"
check "ci.yml: the mac_lint_test output applies the same expression" "$(is test "$(grep -cF "\${{ ($eligible) && " "$ci")" = 1)"
check "ci.yml: only the owner's same-repository pull requests and the nightly run are eligible" "$(is grep -qF "(github.event_name == 'schedule' || github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository && github.event.pull_request.user.login == 'kaeawc'" <<<"$eligible")"
check "ci.yml: the nightly run is eligible on this repository only" "$(is grep -qF "github.repository == 'auto-mobile-oss/simee' && (github.event_name == 'schedule'" <<<"$eligible")"
check "ci.yml: only nightly-red can write issues" "$(is test "$(grep -c 'issues: write' "$ci")" = 1 -a -n "$(job nightly-red | grep 'issues: write')")"
check "ci.yml: only runs the owner pushed and started are eligible" "$(is grep -qF "github.actor == 'kaeawc' && github.triggering_actor == 'kaeawc'" <<<"$eligible")"
check "ci.yml: pushes (main included) are never eligible" "$(is test -z "$(grep -F "'push'" <<<"$eligible")")"
# shellcheck disable=SC2016 # a workflow expression, matched literally
check "ci.yml: mac-route passes the run's token for the queue count" "$(is grep -qF 'MAC_QUEUE_READ_TOKEN: ${{ github.token }}' <<<"$route_job")"
check "ci.yml: mac-route may read Actions" "$(is grep -qE '^      actions: read' <<<"$route_job")"
check "ci.yml: the runner-listing secret is named once" "$(is test "$(grep -c 'secrets.SIMEE_MAC_RUNNER_READ_TOKEN' "$ci")" = 1)"
check "ci.yml: the secret is in the mac-route job" "$(is grep -q 'secrets.SIMEE_MAC_RUNNER_READ_TOKEN' <<<"$route_job")"
check "ci.yml: the pull request's scope script runs in another job" "$(is test -n "$(grep 'ci-scope.py' <<<"$changes_job")" -a -z "$(grep -e 'ci-scope' -e '^ *- id: scope$' <<<"$route_job")")"
# The route job runs no pull request code: a checkout of the base commit's routing scripts alone,
# then the Mac route, then the Linux pools' route (linux-pool-routing.sh).
steps=$(grep -E '^      - ' <<<"$route_job")
check "ci.yml: mac-route has three steps, checkout then the two routes" "$(is test "${steps// \# v7.0.1/}" = "$(printf '      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n      - id: route\n      - id: linux-route')")"
# shellcheck disable=SC2016 # a workflow expression, matched literally
check "ci.yml: mac-route checks out the base commit" "$(is grep -qF 'ref: ${{ github.event.pull_request.base.sha || github.event.merge_group.base_sha || github.sha }}' <<<"$route_job")"
check "ci.yml: mac-route checks out only the routing scripts" "$(is test "$(grep -A3 -x '          sparse-checkout: |' <<<"$route_job" | sed 1d | head -2)" = "$(printf '            scripts/ci/mac-pool-routing.sh\n            scripts/ci/linux-pool-routing.sh')")"
check "ci.yml: mac-route runs the routing script" "$(is grep -qx '        run: bash scripts/ci/mac-pool-routing.sh' <<<"$route_job")"
# The mac_* outputs: in mac-route only, reading its route step (and `changes`' lint), never the
# pull request's scope step.
outputs=$(grep -E '^      mac_[a-z_]+:' "$ci")
check "ci.yml: the mac_* outputs are mac-route's" "$(is test "$(grep -cE '^      mac_[a-z_]+:' <<<"$route_job")" = 1 -a "$(grep -c . <<<"$outputs")" = 1)"
refs=$(grep -oE '(steps|needs)\.[a-z_-]+\.outputs\.[a-z_]+' <<<"$outputs" | sort -u | tr '\n' ' ')
check "ci.yml: the mac_lint_test output reads only the route step" "$(is test "$refs" = 'steps.route.outputs.lint_test ')"
check "ci.yml: no mac_* output reads the scope step" "$(is test -z "$(grep 'steps.scope' <<<"$outputs")")"
check "ci.yml: lint-test reads the gated output" "$(is test "$(grep -cE "runs-on: \\$\\{\\{ needs.mac-route.outputs.mac_lint_test == 'self-hosted'" "$ci")" = 1)"
check "ci.yml: only lint-test can run on the owner's Mac" "$(is test "$(grep -c 'simee-mac' <<<"$(grep -E '^    runs-on:' "$ci")")" = 1)"
# mac-runner-lost is two steps of ci-ok: after every job (lint-test included), even when one
# failed, and never able to change ci-ok's result.
ok_job=$(job ci-ok)
check "ci.yml: there is no separate mac-runner-lost job" "$(is test -z "$(job mac-runner-lost)")"
check "ci.yml: ci-ok runs the lost-runner script, always, only for a self-hosted route" "$(is test "$(grep -cE "^      - if: always\(\) && needs.mac-route.outputs.mac_lint_test == 'self-hosted'$|^        run: bash scripts/ci/mac-runner-lost.sh$" <<<"$ok_job")" = 5)"
check "ci.yml: ci-ok reads each self-hosted job's wait once, after the jobs" "$(is grep -qxF '        run: bash scripts/ci/mac-queue-wait.sh' <<<"$ok_job")"
# Six: the lost-runner pair, the queue-wait pair, and main-range.sh's checkout and run (#4216).
check "ci.yml: ci-ok's advisory steps can't fail it" "$(is test "$(grep -c 'continue-on-error: true' <<<"$ok_job")" = 6)"
check "ci.yml: ci-ok's main-range steps can't fail it" "$(is test "$(grep -B2 -A8 'main-range.sh' <<<"$ok_job" | grep -c 'continue-on-error: true')" -ge 2)"
check "ci.yml: no job polls for the queue (mac-runner-queue held a runner, #3952)" "$(is test -z "$(job mac-runner-queue)" -a -z "$(grep -rn 'mac-queue-watchdog' "$ci")")"
check "ci.yml: ci-ok may read Actions" "$(is grep -qE '^      actions: read' <<<"$ok_job")"
check "ci.yml: ci-ok waits for runner-scope and mac-route" "$(is grep -qE '^    needs: \[runner-scope, mac-route,' <<<"$ok_job")"
check "ci.yml: ci-ok waits for checks" "$(is grep -qE '^    needs: .*checks' <<<"$ok_job")"
check "ci.yml: ci-ok waits for lint-test" "$(is grep -qE '^    needs: .*lint-test' <<<"$ok_job")"
check "ci.yml: mac-route doesn't wait for runner-scope, which runs the pull request's scripts" "$(is test -z "$(grep -E '^    needs:' <<<"$route_job")")"
checks_job=$(job checks)
check "ci.yml: fmt and docs-scripts are one checks job, beside runner-scope" "$(is test -z "$(job fmt)$(job docs-scripts)$(job changes)" -a -n "$(grep 'scripts/ci/checks.sh' <<<"$checks_job")" -a "$(grep -E '^    needs:' <<<"$checks_job")" = '    needs: checks-host')"
# checks-host is skipped unless MEK_JOBS names checks or script-tests, so checks starts at once.
check "ci.yml: checks-host, the one job checks needs, waits for no other" "$(is test -n "$(job checks-host)" -a -z "$(grep -E '^    needs:' <<<"$(job checks-host)")")"
action="$root/.github/actions/rust-toolchain/action.yml"
# shellcheck disable=SC2016 # $COMPONENTS is matched literally
check "rust-toolchain: on the Mac it checks, never installs" "$(is grep -qF 'run: bash scripts/ci/self-hosted-mac.sh toolchain $COMPONENTS' "$action")"

# --- post-merge-mac.yml (#4220): main's hourly run takes a free Mac, else hosted ---

# The workflow's `route` job runs the same script with no MAC_QUEUE_READ_TOKEN: it never waits in a
# queue for a Mac, and it counts no pull request runs.
runners "$(runner simee-mac-1 online false simee-mac)" "$(runner simee-mac-2 online true simee-mac)"
route
check "a push with a Mac online and idle: self-hosted" "$(is routes self-hosted)"
runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 online true simee-mac)"
route
check "a push with every Mac busy (no queue token): hosted" "$(is all_hosted)"
check "a push with every Mac busy counts no queue" "$(is test -z "$(grep 'workflows/.*/runs' "$FAKE_GH_LOG")")"
runners "$(runner simee-mac-1 offline false simee-mac)" "$(runner simee-mac-2 offline false simee-mac)"
route
check "a push with the Macs offline: hosted" "$(is all_hosted)"
runners
route
check "a push with no runner at all: hosted" "$(is all_hosted)"
runners "$(runner simee-mac-1 online false simee-mac)"
route ELIGIBLE=
check "a run the workflow's expression leaves out (a fork, a dispatch): hosted" "$(is all_hosted)"

pm="$root/.github/workflows/post-merge-mac.yml"
pm_job() { awk -v j="  $1:" '$0 == j { on = 1; print; next } on && /^  [a-z][a-z0-9-]*:$/ { exit } on' "$pm"; }
pm_route=$(pm_job route | grep -v "^ *#")
pm_eligible=$(grep -E '^      - id: route$' -A1 <<<"$pm_route" | sed -n 's/^        if: //p')
check "post-merge-mac.yml: the route step has one eligibility expression" "$(is test "$(grep -c . <<<"$pm_eligible")" = 1)"
check "post-merge-mac.yml: the output applies the same expression" "$(is test "$(grep -cF "\${{ ($pm_eligible) && " "$pm")" = 1)"
check "post-merge-mac.yml: only a push to this repository's main and its scheduled run are eligible" "$(is test "$pm_eligible" = "vars.SIMEE_MAC_POOL_ENABLED == 'true' && github.repository == 'auto-mobile-oss/simee' && (github.event_name == 'push' || github.event_name == 'schedule') && github.ref == 'refs/heads/main'")"
check "post-merge-mac.yml: no pull request, fork or dispatch event in the expression" "$(is test -z "$(grep -E 'pull_request|dispatch|fork' <<<"$pm_eligible")")"
check "post-merge-mac.yml: the runner-listing secret is named once, in route" "$(is test "$(grep -c 'secrets.SIMEE_MAC_RUNNER_READ_TOKEN' "$pm")" = 1 -a -n "$(grep 'secrets.SIMEE_MAC_RUNNER_READ_TOKEN' <<<"$pm_route")")"
check "post-merge-mac.yml: route passes no queue token" "$(is test -z "$(grep MAC_QUEUE_READ_TOKEN <<<"$pm_route")")"
check "post-merge-mac.yml: route checks out the routing script alone" "$(is grep -qx '          sparse-checkout: scripts/ci/mac-pool-routing.sh' <<<"$pm_route")"
check "post-merge-mac.yml: route runs no other script" "$(is test "$(grep -c 'run:' <<<"$pm_route")" = 1)"
# shellcheck disable=SC2016 # a workflow expression, matched literally
check "post-merge-mac.yml: lint-test reads the gated output" "$(is test "$(grep -cF "runs-on: \${{ needs.route.outputs.lint_test == 'self-hosted' && fromJSON('[\"self-hosted\",\"simee-mac\"]') || 'macos-26' }}" "$pm")" = 1)"
check "post-merge-mac.yml: only lint-test can run on the owner's Mac" "$(is test "$(grep -c 'simee-mac' <<<"$(grep -E '^    runs-on:' "$pm")")" = 1)"
check "post-merge-mac.yml: lint-test waits for route" "$(is grep -qE '^    needs: \[scope, route\]' <<<"$(pm_job lint-test)")"
check "post-merge-mac.yml: lint-test is split in two halves" "$(is grep -qx '        part: \[crates, apps\]' <<<"$(pm_job lint-test)")"
check "post-merge-mac.yml: the Mac's setup and cleanup steps are there" "$(is test "$(grep -c 'uses: ./.github/actions/self-hosted-mac' "$pm")" = 2)"
check "post-merge-mac.yml: the route job can't write anything" "$(is test -z "$(grep -E 'issues: write|contents: write' "$pm")")"
check "main-red.yml reports a red Post-merge Mac" "$(is grep -qx '      - Post-merge Mac' "$root/.github/workflows/main-red.yml")"

# --- jq 1.6 ---
# jq 1.6 (Ubuntu 22.04's) rejects a variable named after one of its keywords (`$label`), so a
# filter that binds one never compiles there, whatever jq runs this test.
jq16_keywords='__loc__|and|as|catch|def|elif|else|end|foreach|if|import|include|label|module|or|reduce|then|try'
keyword_vars=$(cd "$root" && grep -nE -- "--(arg|argjson|slurpfile|rawfile) +($jq16_keywords)\b|\bas +\\\$($jq16_keywords)\b" \
  scripts/ci/*.sh | grep -v '^scripts/ci/test-mac-pool.sh:')
# shellcheck disable=SC2016 # the jq variables are named literally
[ -z "$keyword_vars" ] || printf 'jq 1.6 keyword as a variable name; rename it (for example --arg want "$label" and $want):\n%s\n' "$keyword_vars"
check "jq filters name no variable after a jq 1.6 keyword" "$(is test -z "$keyword_vars")"

if [ "$fails" -gt 0 ]; then
  echo "test-mac-pool: $fails failure(s)"
  exit 1
fi
echo "test-mac-pool: all passed"
