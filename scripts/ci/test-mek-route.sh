#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/mek-route.sh against saved `check-runs` answers, with a `gh` that answers from a file and a
# job-scope.sh that prints given scopes:
#
#   bash scripts/ci/test-mek-route.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-mek-route.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
mkdir "$work/bin"
cat >"$work/bin/gh" <<'STUB'
#!/usr/bin/env bash
n=$(($(cat "$STUB/reads" 2>/dev/null || echo 0) + 1))
echo "$n" >"$STUB/reads"
[[ -e $STUB/down ]] && { echo "gh: API rate limit exceeded (HTTP 403)" >&2; exit 1; }
f=$STUB/answer.$n
[[ -e $f ]] || f=$STUB/answer
printf '{"check_runs":[%s]}' "$(paste -sd, "$f")"
STUB
cat >"$work/scope.sh" <<'STUB'
#!/usr/bin/env bash
if [[ ${1:-} == --decide ]]; then exec bash "$REAL_SCOPE" "$@"; fi
[[ -e $STUB/noscope ]] && exit 1
cat "$STUB/scopes"
STUB
chmod +x "$work/bin/gh"
all=$'linux=true\nlint=true\ndesktop=true\nondevice=true\ntests=all'
c() { # name, conclusion ("" for in progress), title[, started, app]
  local status=completed conclusion="\"$2\""
  [[ -n $2 ]] || status=in_progress conclusion=null
  printf '{"name":"%s","app":{"id":%s},"status":"%s","conclusion":%s,"started_at":"%s","output":{"title":"%s"}}\n' "$1" "${5:-6201009}" "$status" "$conclusion" "${4:-2026-12-26T12:00:00Z}" "${3:-}"
}
reset() {
  rm -rf "$work/s"
  mkdir "$work/s"
  printf '%s\n' "$all" >"$work/s/scopes"
  : >"$work/s/answer"
}
route() { # MEK_JOBS: sets out and rc
  rc=0
  out=$(PATH="$work/bin:$PATH" STUB=$work/s REAL_SCOPE=$here/job-scope.sh JOB_SCOPE=$work/scope.sh GITHUB_OUTPUT='' MEK_JOBS=$1 \
    GITHUB_EVENT_NAME=${EVENT:-pull_request} GITHUB_REPOSITORY=o/r HEAD_SHA=abc MEK_ROUTE_POLL=0.1 MEK_ROUTE=${ROUTE:-} MEK_ALIVE_WAIT=${ALIVE:-1} \
    MEK_ROUTE_WAIT=${WAIT:-2} bash "$here/mek-route.sh" 2>&1) || rc=$?
}
want() { # description, exit code, done list[, text in the output]
  local got
  got=$(sed -n 's/^done=//p' <<<"$out")
  if [[ $rc == "$2" && $got == "$3" && $out == *"${4:-}"* ]]; then echo "ok   $1"; else
    echo "FAIL $1 (exit $rc, done=$got): $out"
    fails=$((fails + 1))
  fi
}
answer() { cat >"$work/s/${1:-answer}"; }
lint_ok() {
  c "mek / linux-lint" success Passed
  c "mek / linux-doc" success Passed
}

reset
route ''
want "MEK_JOBS empty waits for nothing" 0 ,
EVENT=push route linux-lint
want "a push waits for nothing" 0 ,
route kvm-arm64-smoke
want "a job that isn't routed here is left alone" 0 ,

reset
{ lint_ok && c "mek / linux-lint-codecs" success Passed; } | answer
route linux-lint
want "every check passed: the job is done" 0 ,linux-lint, "mek passed it"
{ lint_ok && c "mek / linux-lint-codecs" neutral Skipped; } | answer
route linux-lint
want "a check that may be skipped counts as passed" 0 ,linux-lint,
{ c "mek / linux-lint" neutral Skipped && c "mek / linux-doc" success Passed && c "mek / linux-lint-codecs" success Passed; } | answer
route linux-lint
want "a skipped check of a job with work is no answer" 0 , "runs here"
{ lint_ok && c "mek / linux-lint-codecs" failure "Failed with exit code 101"; } | answer
route linux-lint
want "a command that failed is red, and doesn't run here" 1 ,linux-lint, "::error::linux-lint"
for title in "No machine" "The machine never reported" "The machine couldn't run it" "Timed out" "No answer" "Cancelled" ""; do
  { lint_ok && c "mek / linux-lint-codecs" failure "$title"; } | answer
  route linux-lint
  want "\"$title\" is no answer: it runs here" 0 , "runs here"
done
{ c "mek / linux-lint" failure "No machine" && c "mek / linux-doc" failure "Failed with exit code 1"; } | answer
route linux-lint
want "a failed command wins over a missing machine" 1 ,linux-lint,
{ lint_ok && c "mek / linux-lint-codecs" success Passed 2026-12-26T12:00:00Z 15368 && c mek failure Failed; } | answer
route linux-lint
want "another App's check doesn't count, and a finished verdict ends the wait" 0 , "no answer"
{ lint_ok && c "mek / linux-lint-codecs" failure "Failed with exit code 101" 2026-12-26T11:00:00Z && c "mek / linux-lint-codecs" success Passed; } | answer
route linux-lint
want "the newest of two checks counts" 0 ,linux-lint,

# What the change reaches.
reset
printf 'linux=false\nlint=false\ndesktop=false\ntests=\n' >"$work/s/scopes"
route linux-lint,wasm,mac-cross-lint
want "a change that reaches nothing is done at once, with no read" 0 ,linux-lint,mac-cross-lint,wasm, "doesn't reach it"
[[ ! -e $work/s/reads ]] || {
  echo "FAIL it read mek's checks"
  fails=$((fails + 1))
}
printf 'linux=false\nlint=false\ndesktop=true\ntests=\n' >"$work/s/scopes"
{ c "mek / mac-lint" neutral Skipped && c "mek / mac-doc" neutral Skipped && c "mek / mac-lint-desktop" success Passed && c "mek / mac-lint-scene" success Passed; } | answer
route mac-cross-lint
want "a desktop change needs only the desktop's lint and its 3D scene's" 0 ,mac-cross-lint,
{ c "mek / mac-lint" neutral Skipped && c "mek / mac-doc" neutral Skipped && c "mek / mac-lint-desktop" success Passed && c "mek / mac-lint-scene" neutral Skipped; } | answer
route mac-cross-lint
want "the 3D scene's lint skipped on a desktop change is no answer" 0 , "runs here"
{ c "mek / mac-lint" neutral Skipped && c "mek / mac-doc" neutral Skipped && c "mek / mac-lint-desktop" neutral Skipped && c "mek / mac-lint-scene" success Passed; } | answer
route mac-cross-lint
want "the desktop's lint skipped on a desktop change is no answer" 0 , "runs here"
reset
touch "$work/s/noscope"
c "mek / wasm" neutral Skipped | answer
route wasm
want "unreadable scopes: every job has work" 0 , "runs here"

# Waiting.
reset
c "mek / repo-rules" success "Rules hold" | answer answer.1
{ c "mek / repo-rules" success && c "mek / wasm" ""; } | answer answer.2
{ c "mek / wasm" success Passed && c "mek / windows-cross-lint" failure "No machine"; } | answer
route wasm,windows-cross-lint
want "waits, then each job by its own answer" 0 ,wasm, "windows-cross-lint: mek has no answer"
reset
route wasm
want "mek posts nothing: the jobs run here after the short wait" 0 , "No check from mek in 1 s"
reset
c "mek / repo-rules" success | answer
route wasm
want "mek is at work but late: the jobs run here after the long wait" 0 , "didn't finish in 2 s"
reset
touch "$work/s/down"
route wasm
want "GitHub's API refuses: the jobs run here, and it says so" 0 , "refused the last read of mek's checks (gh: API rate limit exceeded"

# ci-ok's check of the skips.
verify() { # wasm's result, mek-route's result, its done list (the other jobs passed here)
  local j others=
  for j in linux linux-lint linux-tls-off mac-cross-lint windows-cross-lint checks script-tests ondevice-android; do others+="\"$j\":{\"result\":\"success\"},"; done
  rc=0
  out=$(MEK_JOBS=${JOBS-wasm} GITHUB_EVENT_NAME=pull_request NEEDS_JSON="{$others\"wasm\":{\"result\":\"$1\"},\"mek-route\":{\"result\":\"$2\",\"outputs\":{\"done\":\"$3\"}}}" \
    bash "$here/mek-route.sh" --verify 2>&1) || rc=$?
}
verify success success ,
want "verify: a job that ran here passes" 0 ""
verify skipped success ,wasm,
want "verify: a job mek answered passes" 0 ""
verify skipped success ,
want "verify: a skip mek-route didn't list is red" 1 "" "::error::wasm"
verify skipped failure ,wasm,
want "verify: a skip after a failed mek-route is red" 1 ""
verify failure success ,
want "verify: a job that failed here is red" 1 ""
verify skipped skipped ""
want "verify: a skip with mek-route skipped is red" 1 ""
JOBS='' verify success skipped ""
want "verify: MEK_JOBS empty, every job ran here" 0 ""
JOBS='' verify skipped skipped ""
want "verify: a skip is red with MEK_JOBS empty too" 1 ""
JOBS='' verify skipped success ,wasm,
want "verify: MEK_JOBS emptied after mek-route ran" 0 ""
verify success skipped ""
want "verify: MEK_JOBS set after mek-route was skipped" 0 ""
rc=0
out=$(NEEDS_JSON='{"mek-route":{"result":"success","outputs":{"done":",wasm,"}}}' bash "$here/mek-route.sh" --verify 2>&1) || rc=$?
want "verify: a job missing from the needs is red" 1 "" "::error::linux-lint is missing"
linux_verify() { # linux-host's result, linux's (default: mek answered it)
  local j others=
  for j in linux-lint linux-tls-off mac-cross-lint windows-cross-lint wasm ondevice-android checks script-tests; do others+="\"$j\":{\"result\":\"success\"},"; done
  rc=0
  out=$(NEEDS_JSON="{$others\"linux\":{\"result\":\"${2:-skipped}\"},\"linux-host\":{\"result\":\"$1\"},\"mek-route\":{\"result\":\"success\",\"outputs\":{\"done\":\",linux,\"}}}" \
    bash "$here/mek-route.sh" --verify 2>&1) || rc=$?
}
linux_verify success
want "verify: linux on mek, the rest of its tests here" 0 ""
for result in skipped failure cancelled; do
  linux_verify "$result"
  want "verify: linux on mek with linux-host $result is red" 1 "" "::error::mek answered linux"
done
linux_verify skipped success
want "verify: linux ran here, so linux-host needn't" 0 ""

reset
c "mek / ondevice-android" success Passed | answer
route ondevice-android
want "ondevice-android: mek passed it" 0 ,ondevice-android,
c "mek / ondevice-android" neutral Skipped | answer
route ondevice-android
want "ondevice-android: a skip by mek runs it on GitHub" 0 , "no answer"
c "mek / ondevice-android" failure "Failed with exit code 3" | answer
route ondevice-android
want "ondevice-android: a failed test is red" 1 ,ondevice-android, "::error::"
c "mek / ondevice-android" failure "No machine" | answer
route ondevice-android
want "ondevice-android: no machine runs it on GitHub" 0 ,

reset
c "mek / linux-tls-off" success Passed | answer
route linux-tls-off
want "linux-tls-off: mek passed it" 0 ,linux-tls-off,
c "mek / linux-tls-off" neutral Skipped | answer
route linux-tls-off
want "linux-tls-off: a skip by mek runs it on GitHub" 0 , "no answer"

c "mek / linux-tests" "" | answer answer.1
c "mek / linux-tests" success Passed | answer
rm -f "$work/s/reads"
route linux
want "linux: waits for its tests, then takes them" 0 ,linux,
c "mek / linux-tests" failure "Failed with exit code 100" | answer
rm -f "$work/s/answer.1"
route linux
want "linux: failed tests are red" 1 ,linux, "::error::linux"
c "mek / linux-tests" failure "No machine" | answer
route linux
want "linux: tests without a machine run the job on GitHub" 0 , "runs here"

# The route of `checks` and `script-tests` (ci.yml's checks-host).
reset
checks_ok() { for n in $(bash "$here/mek-route.sh" --checks checks); do c "mek / $n" success Passed; done; }
{ checks_ok && c "mek / script-tests" success Passed; } | answer
ROUTE=checks route checks,script-tests,linux
want "checks-host: mek passed both, and linux isn't its job" 0 ,checks,script-tests,
route checks,script-tests
want "mek-route leaves the two to checks-host" 0 ,
ROUTE=checks route linux
want "checks-host waits for nothing when neither is named" 0 ,
{ checks_ok | sed '1d' && c "mek / checks-text" failure "Timed out" && c "mek / script-tests" success Passed; } | answer
ROUTE=checks route checks,script-tests
want "one check of checks without an answer: checks runs here, script-tests doesn't" 0 ,script-tests, "checks: mek has no answer"
{ checks_ok | sed '1d' && c "mek / checks-text" failure "Failed with exit code 2" && c "mek / script-tests" success Passed; } | answer
ROUTE=checks route checks,script-tests
want "one failed check of checks is red" 1 ,checks,script-tests, "::error::checks"
{ checks_ok && c "mek / script-tests" ""; } | answer
ROUTE=checks route checks,script-tests
want "script-tests stalls on mek: it runs here after the long wait" 0 ,checks, "didn't finish in 2 s"
{ c "mek / repo-rules" success && c mek success Passed; } | answer
ROUTE=checks route checks,script-tests
want "named in MEK_JOBS but not in mek's pipeline: both run here" 0 , "script-tests: mek has no answer"
reset
ROUTE=checks route checks,script-tests
want "mek is down: both run here after the short wait" 0 , "No check from mek in 1 s"
checks_verify() { # checks' result, checks-host's result, its done list
  local j others=
  for j in linux linux-lint linux-tls-off mac-cross-lint windows-cross-lint wasm script-tests ondevice-android; do others+="\"$j\":{\"result\":\"success\"},"; done
  rc=0
  out=$(NEEDS_JSON="{$others\"checks\":{\"result\":\"$1\"},\"checks-host\":{\"result\":\"$2\",\"outputs\":{\"done\":\"$3\"}},\"mek-route\":{\"result\":\"success\",\"outputs\":{\"done\":\",checks,\"}}}" \
    bash "$here/mek-route.sh" --verify 2>&1) || rc=$?
}
checks_verify success skipped ""
want "verify: checks ran here, checks-host skipped" 0 ""
checks_verify skipped success ,checks,
want "verify: checks on mek, the rest of it here" 0 ""
checks_verify skipped success ,
want "verify: checks skipped, and only mek-route lists it, is red" 1 "" "checks-host (success) doesn't say"
for result in skipped failure cancelled; do
  checks_verify skipped "$result" ,checks,
  want "verify: checks on mek with checks-host $result is red" 1 "" "::error::checks is skipped"
done

# The map and mek's pipeline name the same reports.
# The reports of `checks` and `script-tests` are in mek's pipeline all together or not at all.
want_reports=$(sed -n 's/^routed=(\(.*\))$/\1/p' "$here/mek-route.sh" | tr ' ' '\n' | while read -r j; do
  bash "$here/mek-route.sh" --checks "$j" | tr ' ' '\n'
done | sed 's/[:?].*//' | sort)
got_reports=$(grep -oE 'report: "[^"]+"' "$root/mek/pull-request.js" | sed 's/report: "//; s/"//' | grep -vxF repo-rules | grep -vxE 'checks-[a-z-]+|script-tests' | sort)
if [[ -n $want_reports && $want_reports == "$got_reports" ]]; then echo "ok   mek/pull-request.js reports what mek-route waits for"; else
  echo "FAIL mek/pull-request.js reports [$(tr '\n' ' ' <<<"$got_reports")], mek-route waits for [$(tr '\n' ' ' <<<"$want_reports")]"
  fails=$((fails + 1))
fi

want_reports=$(sed -n 's/^routed_checks=(\(.*\))$/\1/p' "$here/mek-route.sh" | tr ' ' '\n' | while read -r j; do
  bash "$here/mek-route.sh" --checks "$j" | tr ' ' '\n'
done | sort)
got_reports=$(grep -oE 'report: "[^"]+"' "$root/mek/pull-request.js" | sed 's/report: "//; s/"//' | grep -xE 'checks-[a-z-]+|script-tests' | sort)
if [[ -n $want_reports && (-z $got_reports || $want_reports == "$got_reports") ]]; then echo "ok   mek/pull-request.js reports all of checks and script-tests, or none"; else
  echo "FAIL mek/pull-request.js reports [$(tr '\n' ' ' <<<"$got_reports")] of checks and script-tests, checks-host waits for [$(tr '\n' ' ' <<<"$want_reports")]"
  fails=$((fails + 1))
fi

[[ $fails == 0 ]] || {
  echo "$fails failed"
  exit 1
}
