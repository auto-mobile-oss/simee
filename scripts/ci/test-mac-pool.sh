#!/usr/bin/env bash
# Tests for scripts/ci/mac-pool-routing.sh, scripts/ci/mac-queue-watchdog.sh and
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
cat >"$bin/xcrun" <<'EOF'
#!/usr/bin/env bash
echo 'Xcode 99.0'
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

# route [VAR=value...]: runs the router with every input set for an eligible, enabled run with
# the token set; arguments override them. Output in $out, the GITHUB_OUTPUT file in
# $work/output, the summary in $work/summary.
route() {
  rm -f "$work/output" "$work/summary" "$FAKE_GH_LOG"
  out=$(env SIMEE_MAC_POOL_ENABLED=true ELIGIBLE=true \
    SIMEE_MAC_RUNNER_READ_TOKEN=secret GITHUB_REPOSITORY=kaeawc/simee \
    GITHUB_OUTPUT="$work/output" GITHUB_STEP_SUMMARY="$work/summary" \
    FAKE_GH_RESPONSE="$work/runners.json" "$@" bash "$here/mac-pool-routing.sh" 2>&1)
  status=$?
}
routes() { # expected lint_test, emu_desktop, emu_desktop_alone: what GITHUB_OUTPUT holds
  [ "$status" -eq 0 ] &&
    [ "$(cat "$work/output")" = "$(printf 'lint_test=%s\nemu_desktop=%s\nemu_desktop_alone=%s' "$1" "$2" "$3")" ]
}
all_hosted() { routes hosted hosted hosted; }

runners "$(runner simee-mac-1 online false simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
route
check "two idle runners take both jobs" "$(is routes self-hosted self-hosted self-hosted)"
check "the runners are listed with the token" "$(is grep -q 'api --paginate /repos/kaeawc/simee/actions/runners?per_page=100 token=secret' "$FAKE_GH_LOG")"
# shellcheck disable=SC2016 # the backticks are Markdown, matched literally
check "the summary has a row per case" "$(is grep -qF '| `emu-desktop` alone | self-hosted |' "$work/summary")"

runners "$(runner simee-mac-1 online true simee-mac)" "$(runner simee-mac-2 online false simee-mac)"
route
check "one idle runner: lint-test self-hosted, emu-desktop beside it hosted, alone self-hosted" "$(is routes self-hosted hosted self-hosted)"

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

# Two pages, one idle runner on each (gh --paginate prints one object per page).
{
  printf '{"runners":[%s]}\n' "$(runner simee-mac-1 online false simee-mac)"
  printf '{"runners":[%s]}\n' "$(runner simee-mac-2 online false simee-mac)"
} >"$work/runners.json"
route
check "runners on two pages are counted" "$(is routes self-hosted self-hosted self-hosted)"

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

# --- mac-runner-lost.sh ---

rjob() { # name conclusion runner labels-json steps-json
  printf '{"id":1,"name":"%s","status":"completed","conclusion":"%s","runner_name":"%s","labels":%s,"steps":%s}' "$1" "$2" "$3" "$4" "$5"
}
mac_labels='["self-hosted","simee-mac"]'
ok_steps='[{"name":"a","conclusion":"success"},{"name":"b","conclusion":"cancelled"}]'
failed_steps='[{"name":"a","conclusion":"success"},{"name":"b","conclusion":"failure"}]'
lost() {
  rm -f "$work/summary" "$FAKE_GH_LOG"
  out=$(env GH_TOKEN=t GITHUB_REPOSITORY=kaeawc/simee GITHUB_RUN_ID=42 GITHUB_RUN_ATTEMPT=2 \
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
mac() {
  local vars=()
  while [[ ${1:-} == *=* ]]; do
    vars+=("$1")
    shift
  done
  rm -f "$work/env"
  out=$(env GITHUB_EVENT_NAME=pull_request GITHUB_REPOSITORY=kaeawc/simee HEAD_REPO=kaeawc/simee \
    PR_AUTHOR=kaeawc GITHUB_ACTOR=kaeawc GITHUB_TRIGGERING_ACTOR=kaeawc GITHUB_JOB=lint-test \
    GITHUB_ENV="$work/env" RUNNER_NAME=simee-mac-1 RUNNER_TEMP="$work/runner-temp" RUNNER_ARCH=ARM64 \
    RUNNER_WORKSPACE="$work/runner-work" \
    DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer RUSTUP_HOME="$work/rustup" \
    ${vars[@]+"${vars[@]}"} bash "$shm" "$@" 2>&1)
  status=$?
}
mkdir -p "$work/runner-temp"

mac setup
check "setup: the owner's same-repository pull request is accepted" "$(is test "$status" -eq 0)"
check "setup: the target dir is the runner's, per job" "$(is grep -qx "CARGO_TARGET_DIR=$work/runner-work/simee-ci.noindex/target/lint-test" "$work/env")"
check "setup: HOME moves under RUNNER_TEMP" "$(is grep -qx "HOME=$work/runner-temp/simee-job/home" "$work/env")"
check "setup: rustup is read, never auto-installed into" "$(is grep -qx 'RUSTUP_AUTO_INSTALL=0' "$work/env")"
check "setup: Xcode is pinned for the job" "$(is grep -qx 'DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer' "$work/env")"
for refused in GITHUB_EVENT_NAME=push HEAD_REPO=someone/simee PR_AUTHOR=someone GITHUB_REPOSITORY=someone/simee \
  GITHUB_ACTOR=someone GITHUB_TRIGGERING_ACTOR=someone; do
  mac "$refused" setup
  check "setup: refuses $refused" "$(is test "$status" -ne 0 -a ! -e "$work/env")"
done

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
mkdir -p "$work/runner-temp/simee-job/home" "$target"
printf '#!/usr/bin/env bash\nbash "%s" cleanup\n' "$shm" >"$work/runner-temp/step.sh"
cleanup_step() { # [VAR=value...]
  out=$(env RUNNER_TEMP="$work/runner-temp" RUNNER_WORKSPACE="$work/runner-work" \
    CARGO_TARGET_DIR="$target" "$@" bash "$work/runner-temp/step.sh" 2>&1)
  status=$?
}
cleanup_step
check "cleanup: nothing left running, no warning (its own shells are left out)" "$(is test "$status" -eq 0 -a -z "$(grep '::warning' <<<"$out")")"
check "cleanup: the job's home is removed" "$(is test ! -e "$work/runner-temp/simee-job")"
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
route_job=$(job mac-route)
changes_job=$(job changes)
# The eligibility expression: the route step's `if`, repeated in both `mac_*` outputs.
eligible=$(sed -n "s/^ *if: \(vars.SIMEE_MAC_POOL_ENABLED == 'true' .*\)$/\1/p" "$ci")
check "ci.yml: the route step has one eligibility expression" "$(is test "$(grep -c . <<<"$eligible")" = 1)"
check "ci.yml: both mac_* outputs apply the same expression" "$(is test "$(grep -cF "\${{ ($eligible) && " "$ci")" = 2)"
check "ci.yml: only the owner's same-repository pull requests are eligible" "$(is grep -qF "github.event_name == 'pull_request' && github.event.pull_request.head.repo.full_name == github.repository && github.event.pull_request.user.login == 'kaeawc'" <<<"$eligible")"
check "ci.yml: only runs the owner pushed and started are eligible" "$(is grep -qF "github.actor == 'kaeawc' && github.triggering_actor == 'kaeawc'" <<<"$eligible")"
check "ci.yml: pushes (main included) are never eligible" "$(is test -z "$(grep -F "'push'" <<<"$eligible")")"
check "ci.yml: the runner-listing secret is named once" "$(is test "$(grep -c 'secrets.SIMEE_MAC_RUNNER_READ_TOKEN' "$ci")" = 1)"
check "ci.yml: the secret is in the mac-route job" "$(is grep -q 'secrets.SIMEE_MAC_RUNNER_READ_TOKEN' <<<"$route_job")"
check "ci.yml: the pull request's scope script runs in another job" "$(is test -n "$(grep 'ci-scope.py' <<<"$changes_job")" -a -z "$(grep -e 'ci-scope' -e '^ *- id: scope$' <<<"$route_job")")"
# The route job runs no pull request code: two steps, a checkout of the base commit's routing
# script alone, then that script.
steps=$(grep -E '^      - ' <<<"$route_job")
check "ci.yml: mac-route has two steps, checkout then route" "$(is test "${steps// \# v7.0.1/}" = "$(printf '      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1\n      - id: route')")"
# shellcheck disable=SC2016 # a workflow expression, matched literally
check "ci.yml: mac-route checks out the base commit" "$(is grep -qF 'ref: ${{ github.event.pull_request.base.sha || github.sha }}' <<<"$route_job")"
check "ci.yml: mac-route checks out only the routing script" "$(is grep -qx '          sparse-checkout: scripts/ci/mac-pool-routing.sh' <<<"$route_job")"
check "ci.yml: mac-route runs the routing script" "$(is grep -qx '        run: bash scripts/ci/mac-pool-routing.sh' <<<"$route_job")"
# The mac_* outputs: in mac-route only, reading its route step (and `changes`' lint), never the
# pull request's scope step.
outputs=$(grep -E '^      mac_[a-z_]+:' "$ci")
check "ci.yml: the mac_* outputs are mac-route's" "$(is test "$(grep -cE '^      mac_[a-z_]+:' <<<"$route_job")" = 2 -a "$(grep -c . <<<"$outputs")" = 2)"
refs=$(grep -oE '(steps|needs)\.[a-z_-]+\.outputs\.[a-z_]+' <<<"$outputs" | sort -u | tr '\n' ' ')
check "ci.yml: the mac_* outputs read only the route step (and changes' lint)" "$(is test "$refs" = 'needs.changes.outputs.lint steps.route.outputs.emu_desktop steps.route.outputs.emu_desktop_alone steps.route.outputs.lint_test ')"
check "ci.yml: no mac_* output reads the scope step" "$(is test -z "$(grep 'steps.scope' <<<"$outputs")")"
check "ci.yml: both macOS jobs read the gated outputs" "$(is test "$(grep -cE "runs-on: \\$\\{\\{ needs.mac-route.outputs.mac_(lint_test|emu_desktop) == 'self-hosted'" "$ci")" = 2)"
lost_job=$(job mac-runner-lost)
check "ci.yml: mac-runner-lost runs the script after both macOS jobs, even when they fail" "$(is test "$(grep -cE 'needs: \[mac-route, lint-test, emu-desktop\]|if: always\(\)|^        run: bash scripts/ci/mac-runner-lost.sh$' <<<"$lost_job")" = 3)"
check "ci.yml: ci-ok doesn't wait for mac-runner-lost" "$(is test -z "$(grep 'mac-runner-lost' <<<"$(job ci-ok)")")"
check "ci.yml: ci-ok waits for mac-route" "$(is grep -qE '^    needs: \[changes, mac-route,' <<<"$(job ci-ok)")"
action="$root/.github/actions/rust-toolchain/action.yml"
# shellcheck disable=SC2016 # $COMPONENTS is matched literally
check "rust-toolchain: on the Mac it checks, never installs" "$(is grep -qF 'run: bash scripts/ci/self-hosted-mac.sh toolchain $COMPONENTS' "$action")"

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
