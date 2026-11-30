#!/usr/bin/env bash
# Tests for scripts/ci/mac-pool-routing.sh and scripts/ci/mac-queue-watchdog.sh against stub gh,
# timeout, clock and sleep (jq is the real one), so they run on any host with bash and jq:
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
# $work/now and sleep advances it, so the watchdog's minutes pass at once.
bin="$work/bin"
mkdir -p "$bin"
cat >"$bin/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s token=%s\n' "$*" "${GH_TOKEN:-}" >>"$FAKE_GH_LOG"
[ -z "${FAKE_GH_FAIL:-}" ] || exit 1
cat "$FAKE_GH_RESPONSE"
EOF
cat >"$bin/timeout" <<'EOF'
#!/usr/bin/env bash
while [[ $1 == -* ]]; do shift; done
shift
exec "$@"
EOF
cat >"$bin/fake-date" <<'EOF'
#!/usr/bin/env bash
cat "$FAKE_NOW"
EOF
cat >"$bin/fake-sleep" <<'EOF'
#!/usr/bin/env bash
echo $(($(cat "$FAKE_NOW") + $1)) >"$FAKE_NOW"
echo "$1" >>"$FAKE_SLEEPS"
EOF
chmod +x "$bin"/*
export PATH="$bin:$PATH" FAKE_GH_LOG="$work/gh.log" FAKE_NOW="$work/now" FAKE_SLEEPS="$work/sleeps"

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

# route [VAR=value...]: runs the router with every input set for an eligible, enabled run in
# which both jobs run and the token is set; arguments override them. Output in $out, the
# GITHUB_OUTPUT file in $work/output, the summary in $work/summary.
route() {
  rm -f "$work/output" "$work/summary" "$FAKE_GH_LOG"
  out=$(env SIMEE_MAC_POOL_ENABLED=true ELIGIBLE=true LINT_TEST_RUNS=true EMU_DESKTOP_RUNS=true \
    SIMEE_MAC_RUNNER_READ_TOKEN=secret GITHUB_REPOSITORY=kaeawc/simee \
    GITHUB_OUTPUT="$work/output" GITHUB_STEP_SUMMARY="$work/summary" \
    FAKE_GH_RESPONSE="$work/runners.json" "$@" bash "$here/mac-pool-routing.sh" 2>&1)
  status=$?
}
routes() { # expected lint_test, expected emu_desktop: what GITHUB_OUTPUT holds
  [ "$status" -eq 0 ] && [ "$(cat "$work/output")" = "$(printf 'lint_test=%s\nemu_desktop=%s' "$1" "$2")" ]
}

runners "$(runner simee-mac-1 online false simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
route
check "two idle runners take both jobs" "$(is routes self-hosted self-hosted)"
check "the runners are listed with the token" "$(is grep -q 'api --paginate /repos/kaeawc/simee/actions/runners?per_page=100 token=secret' "$FAKE_GH_LOG")"
# shellcheck disable=SC2016 # the backticks are Markdown, matched literally
check "the summary has a row per job" "$(is grep -qF '| `emu-desktop` | yes | self-hosted |' "$work/summary")"

runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
route
check "one idle runner: lint-test self-hosted, emu-desktop hosted" "$(is routes self-hosted hosted)"
route LINT_TEST_RUNS=false
check "one idle runner and no lint-test: emu-desktop takes it" "$(is routes hosted self-hosted)"

runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 offline false simee-mac)"
route
check "busy and offline runners take nothing" "$(is routes hosted hosted)"

runners "$(runner mac-small-2 online false automobile-mac)" "$(runner simee-mac-1 online false simee-mac-other)"
route
check "only runners carrying exactly simee-mac count" "$(is routes hosted hosted)"

runners "$(runner simee-mac-1 online false simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
route SIMEE_MAC_POOL_ENABLED=
check "the variable unset: both hosted" "$(is routes hosted hosted)"
check "the variable unset: no API call" "$(is test ! -e "$FAKE_GH_LOG")"
route SIMEE_MAC_POOL_ENABLED=false
check "the variable false: both hosted" "$(is routes hosted hosted)"
route ELIGIBLE=false
check "an ineligible run (a fork, another author) is hosted" "$(is routes hosted hosted)"
check "an ineligible run makes no API call" "$(is test ! -e "$FAKE_GH_LOG")"
check "an ineligible run says why" "$(is grep -q "same-repository pull requests" "$work/summary")"

route SIMEE_MAC_RUNNER_READ_TOKEN=
check "no token: static split, lint-test self-hosted" "$(is routes self-hosted hosted)"
check "no token: no API call" "$(is test ! -e "$FAKE_GH_LOG")"
check "no token: the summary says static split" "$(is grep -q 'static split' "$work/summary")"
route SIMEE_MAC_RUNNER_READ_TOKEN= LINT_TEST_RUNS=false
check "no token and no lint-test: emu-desktop self-hosted" "$(is routes hosted self-hosted)"
route LINT_TEST_RUNS=false EMU_DESKTOP_RUNS=false
check "jobs that don't run stay hosted" "$(is routes hosted hosted)"

route FAKE_GH_FAIL=1
check "a failed API call sends both hosted" "$(is routes hosted hosted)"
check "a failed API call warns" "$(is grep -q '^::warning title=Mac pool routing::Listing the runners failed' <<<"$out")"
echo 'not json' >"$work/runners.json"
route
check "an unreadable answer sends both hosted" "$(is routes hosted hosted)"
echo '{"runners":[{"name":"x","status":"online","labels":[{"name":"simee-mac"}]}]}' >"$work/runners.json"
route
check "a runner without busy is unreadable: both hosted" "$(is routes hosted hosted)"
runners "$(runner simee-mac-1 online false simee-mac)"
route MAC_POOL_ROUTING_TIMEOUT_SECONDS=soon
check "a bad timeout sends both hosted" "$(is routes hosted hosted)"

# Two pages, one idle runner on each (gh --paginate prints one object per page).
{
  printf '{"runners":[%s]}\n' "$(runner simee-mac-1 online false simee-mac)"
  printf '{"runners":[%s]}\n' "$(runner simee-mac-2 online false simee-mac)"
} >"$work/runners.json"
route
check "runners on two pages are counted" "$(is routes self-hosted self-hosted)"

# --- mac-queue-watchdog.sh ---

# The clock starts at 2026-11-29T10:00:00Z (1795946400).
t0=1795946400
job() { # name status created-at label...
  local name=$1 status=$2 created=$3
  shift 3
  local labels
  labels=$(printf '"%s",' "$@")
  printf '{"id":1,"name":"%s","status":"%s","created_at":"%s","labels":[%s]}' "$name" "$status" "$created" "${labels%,}"
}
jobs_page() {
  local IFS=,
  printf '{"total_count":%d,"jobs":[%s]}\n' "$#" "$*" >"$work/jobs.json"
}
watch() {
  echo "$t0" >"$FAKE_NOW"
  rm -f "$work/summary" "$FAKE_SLEEPS" "$FAKE_GH_LOG"
  out=$(env GH_TOKEN=t GITHUB_REPOSITORY=kaeawc/simee GITHUB_RUN_ID=42 GITHUB_RUN_ATTEMPT=2 \
    GITHUB_STEP_SUMMARY="$work/summary" FAKE_GH_RESPONSE="$work/jobs.json" \
    MAC_QUEUE_NOW_CMD=fake-date MAC_QUEUE_SLEEP_CMD=fake-sleep "$@" bash "$here/mac-queue-watchdog.sh" 2>&1)
  status=$?
}

jobs_page "$(job lint-test queued 2026-11-29T09:40:00Z self-hosted simee-mac)" "$(job fmt completed 2026-11-29T09:00:00Z ubuntu-latest)"
watch
check "a job queued 20 minutes is reported" "$(is grep -q '^::warning title=Self-hosted Mac queue::lint-test (self-hosted, simee-mac) has waited 20 minutes' <<<"$out")"
check "the report goes to the summary" "$(is grep -q 'lint-test (self-hosted, simee-mac) has waited 20 minutes' "$work/summary")"
check "a report still exits 0 (advisory)" "$(is test "$status" -eq 0)"
check "it reads this run attempt's jobs" "$(is grep -q 'actions/runs/42/attempts/2/jobs' "$FAKE_GH_LOG")"

jobs_page "$(job lint-test queued 2026-11-29T09:58:00Z self-hosted simee-mac)"
watch MAC_QUEUE_STUCK_SECONDS=300
check "a job queued 2 minutes is reported once it passes the threshold" "$(is grep -q 'has waited 5 minutes' <<<"$out")"
check "it polled every 30 s until then" "$(is test "$(sort -u "$FAKE_SLEEPS")" = 30)"

jobs_page "$(job lint-test in_progress 2026-11-29T09:40:00Z self-hosted simee-mac)" "$(job emu-desktop queued 2026-11-29T09:00:00Z macos-26)"
watch
check "nothing self-hosted queued: it stops after a second look" "$(is test "$status" -eq 0 -a "$(wc -l <"$FAKE_SLEEPS" | tr -d ' ')" = 1)"
check "a hosted job's wait is not reported" "$(is test -z "$(grep '::warning' <<<"$out")")"

echo 'garbage' >"$work/jobs.json"
watch MAC_QUEUE_STUCK_SECONDS=120
check "an unreadable answer warns and stops at the time bound" "$(is test "$status" -eq 0 -a -n "$(grep 'still watching' <<<"$out")" -a -n "$(grep 'time bound' <<<"$out")")"

watch GH_TOKEN=
check "no token: warns, exits 0" "$(is test "$status" -eq 0 -a -n "$(grep 'not checked' <<<"$out")")"
watch MAC_QUEUE_POLL_SECONDS=0
check "a bad interval: warns, exits 0" "$(is test "$status" -eq 0 -a -n "$(grep 'not checked' <<<"$out")")"

jobs_page "$(job 'evil %0A::error::x' queued 2026-11-29T09:00:00Z self-hosted simee-mac)"
watch
check "a job name can't inject a workflow command" "$(is grep -q 'evil %250A::error::x' <<<"$out")"

if [ "$fails" -gt 0 ]; then
  echo "test-mac-pool: $fails failure(s)"
  exit 1
fi
echo "test-mac-pool: all passed"
