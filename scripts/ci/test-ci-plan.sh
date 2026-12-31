#!/usr/bin/env bash
# needs: jq
# Tests scripts/ci/ci-plan.sh (#4116), the plan `ci-ok` hands to ci-verdict:
# 1. each event and scope gives the plan its job's own `if:` in ci.yml would give;
# 2. the plan names every job `ci-ok` needs, and nothing else;
# 3. ci.yml's `if:`s agree with the script (the Mac scopes, the filter, the schedule-only jobs);
# 4. with a `ci-verdict` on the PATH: a skipped planned job is red, a docs-only change is green.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../.." && pwd)"
script="$here/ci-plan.sh"
ci="$root/.github/workflows/ci.yml"
fail=0
check() {
  if [[ $2 == ok ]]; then echo "ok: $1"; else
    echo "FAIL: $1: $2"
    fail=1
  fi
}
# plan EVENT DISPATCH_JOBS OUTPUTS-JSON: the plan's JSON.
plan() { GITHUB_OUTPUT='' EVENT=$1 DISPATCH_JOBS=$2 STEP_OUTPUTS=$3 bash "$script" | sed 's/^plan=//'; }
run() { jq -r --arg j "$2" '.checks[$j] | if . == null then "missing" else .run end' <<<"$1"; }
expect() { # NAME PLAN JOB WANT
  local got
  got=$(run "$2" "$3")
  check "$1" "$([[ $got == "$4" ]] && echo ok || echo "$3 run=$got, want $4")"
}

none='{"mac":"false","desktop_mac":"false","streaming_mac":"false","ondevice":"false","windows":"false"}'
mac='{"mac":"true","desktop_mac":"false","streaming_mac":"false","ondevice":"false","windows":"true"}'
win='{"windows":"true"}'

p=$(plan pull_request "" "$none")
expect "a docs-only pull request skips lint-test" "$p" lint-test false
expect "a docs-only pull request skips windows" "$p" windows false
expect "checks may be skipped on a pull request: --verify judges it" "$p" checks false
expect "a pull request always runs kvm-arm64-smoke (it scopes itself)" "$p" kvm-arm64-smoke true
expect "a pull request leaves lock-rules to mek" "$p" lock-rules missing
expect "a pull request skips lint-intel" "$p" lint-intel false
expect "a pull request skips emu-release" "$p" emu-release false
expect "runner-scope is always planned" "$p" runner-scope true
expect "mac-route is always planned" "$p" mac-route true

p=$(plan pull_request "" "$mac")
expect "a change reaching the Mac runs lint-test" "$p" lint-test true
expect "a change reaching windows runs windows-openh264" "$p" windows-openh264 true
p=$(plan merge_group "" "$mac")
expect "a merge group is scoped like a pull request" "$p" lint-test true
expect "a merge group leaves lock-rules to mek" "$p" lock-rules missing
for one in desktop_mac streaming_mac ondevice; do
  p=$(plan pull_request "" "$(jq -c --arg k "$one" '.[$k]="true"' <<<"$none")")
  expect "$one alone runs lint-test" "$p" lint-test true
done

# A pull request reaches the Mac only with the `ci:mac` label or a macOS-only path (mac-pr-scope.sh, #4220).
p=$(plan pull_request "" "$(jq -c '.pr_mac="false"' <<<"$mac")")
expect "a pull request without the label or a Mac-only path skips lint-test" "$p" lint-test false
p=$(plan pull_request "" "$(jq -c '.pr_mac="true"' <<<"$mac")")
expect "a pull request with the label or a Mac-only path runs lint-test" "$p" lint-test true
p=$(plan pull_request "" "$(jq -c '.pr_mac="true"' <<<"$none")")
expect "pr_mac alone starts nothing (the Mac scopes still decide)" "$p" lint-test false
for ev in merge_group schedule workflow_dispatch; do
  p=$(plan "$ev" "" "$(jq -c '.pr_mac="true"' <<<"$mac")")
  expect "$ev with pr_mac=true runs lint-test" "$p" lint-test true
done

# A push: `lint-test` never runs here (post-merge-mac.yml does), whatever the scopes say.
p=$(plan push "" "$(jq -c '.mac="true"' <<<"$none")")
expect "a push skips lint-test even when mac=true" "$p" lint-test false
expect "a push skips lint-intel" "$p" lint-intel false
expect "a push leaves lock-rules to mek" "$p" lock-rules missing

p=$(plan schedule "" "$mac")
expect "a scheduled run runs lint-intel" "$p" lint-intel true
expect "a scheduled run runs emu-release" "$p" emu-release true
expect "a scheduled run runs lint-test" "$p" lint-test true

# A dispatch: the named jobs, and only those (an empty name list is all).
p=$(plan repository_dispatch "linux, wasm" "$mac")
expect "a dispatch plans a job it names" "$p" linux true
expect "a dispatch plans the second job it names (spaces ignored)" "$p" wasm true
expect "a dispatch doesn't plan checks when it doesn't name it" "$p" checks false
expect "a dispatch doesn't plan lint-test when it doesn't name it" "$p" lint-test false
expect "a dispatch doesn't plan script-tests when it names neither it nor checks" "$p" script-tests false
p=$(plan repository_dispatch "checks" "$mac")
expect "a dispatch of checks plans script-tests too (it was a step of checks)" "$p" script-tests true
p=$(plan repository_dispatch "script-tests" "$mac")
expect "a dispatch of script-tests plans it" "$p" script-tests true
expect "a dispatch of script-tests alone doesn't plan checks" "$p" checks false
p=$(plan repository_dispatch "linux, wasm" "$mac")
expect "a dispatch doesn't plan windows when it doesn't name it" "$p" windows false
expect "a dispatch still plans runner-scope" "$p" runner-scope true
p=$(plan workflow_dispatch "lint-intel" "$none")
expect "a manual run of lint-intel plans it" "$p" lint-intel true
p=$(plan workflow_dispatch "" "$mac")
expect "a manual run of everything plans lint-test" "$p" lint-test true
expect "a manual run of everything plans emu-release" "$p" emu-release true
p=$(plan workflow_dispatch "all" "$win")
expect "a dispatch of all plans windows with its scope" "$p" windows true

# Scopes the script can't read plan nothing wrongly: no outputs means no Mac and no windows.
p=$(plan pull_request "" "")
expect "no outputs: lint-test not planned" "$p" lint-test false

# 2. Every job ci-ok needs has a row, and no other does.
needs=$(sed -n '/^  ci-ok:/,$p' "$ci" | sed -n 's/^    needs: \[\(.*\)\]$/\1/p' | head -1 | tr -d ' ' | tr ',' '\n' | sort | tr '\n' ' ')
rows=$(jq -r '.checks | keys[]' <<<"$(plan pull_request "" "$none")" | sort | tr '\n' ' ')
check "the plan names the jobs ci-ok needs" "$([[ $needs == "$rows" ]] && echo ok || echo "$needs != $rows")"

# mek's jobs (MEK_JOBS): on a pull request the unscoped ones are planned out, and so are the ones mek-route starts
# only when mek has no answer (`mek-route.sh --verify` judges their skips); another scoped one stays planned (it
# starts and skips its steps); a push plans them as before.
p=$(MEK_JOBS=checks,linux-lint plan pull_request "" "$mac")
expect "MEK_JOBS=checks: checks may be skipped" "$p" checks false
expect "checks-host is judged by --verify, not by the plan" "$p" checks-host false
expect "a job mek-route waits for may be skipped" "$p" linux-lint false
expect "mek-route itself is judged by --verify, not by the plan" "$p" mek-route false
expect "so are its jobs with MEK_JOBS empty: it may have been set when mek-route ran" "$(plan pull_request "" "$mac")" linux-lint false
expect "another scoped job mek owns stays planned" "$(MEK_JOBS=kvm-arm64-smoke plan pull_request "" "$mac")" kvm-arm64-smoke true
expect "linux may be skipped: mek-route waits for it" "$(MEK_JOBS=linux plan pull_request "" "$mac")" linux false
expect "linux-host may be skipped: --verify judges it" "$(MEK_JOBS=linux plan pull_request "" "$mac")" linux-host false
expect "ondevice-android may be skipped: mek-route waits for it" "$(MEK_JOBS=ondevice-android plan pull_request "" "$mac")" ondevice-android false
expect "host-app stays planned whoever answers ondevice-android" "$(MEK_JOBS=ondevice-android plan pull_request "" "$mac")" host-app true
expect "a push plans linux" "$(MEK_JOBS=linux plan push "" "$mac")" linux true
expect "mek-route is not planned with MEK_JOBS empty" "$(plan pull_request "" "$mac")" mek-route false
expect "a push plans the jobs mek-route waits for" "$(MEK_JOBS=linux-lint plan push "" "$mac")" linux-lint true
expect "a push doesn't plan mek-route" "$(MEK_JOBS=linux-lint plan push "" "$mac")" mek-route false
expect "a push plans script-tests" "$(MEK_JOBS=script-tests plan push "" "$mac")" script-tests true
expect "MEK_JOBS=script-tests: script-tests may be skipped" "$(MEK_JOBS=script-tests plan pull_request "" "$mac")" script-tests false
expect "a job MEK_JOBS doesn't name stays" "$(MEK_JOBS=checks plan pull_request "" "$mac")" lint-test true
expect "MEK_JOBS=all plans out lint-test" "$(MEK_JOBS=all plan pull_request "" "$mac")" lint-test false
expect "MEK_JOBS=all plans out windows" "$(MEK_JOBS=all plan pull_request "" "$mac")" windows false
expect "a push ignores MEK_JOBS" "$(MEK_JOBS=all plan push "" "$mac")" checks true

# 3. ci.yml's own conditions.
block() { sed -n "/^  $1:\$/,/^  [a-z0-9-]*:\$/p" "$ci"; }
# has JOB FIXED-STRING: a job's block holds it (a variable, so `grep -q` closing early can't fail the pipe).
no_if() {
  local b
  b=$(block "$1")
  ! grep -qE '^    if:' <<<"$b"
}
has() {
  local b
  b=$(block "$1")
  grep -qF -- "$2" <<<"$b"
}
for j in lint-test windows windows-openh264; do
  check "$j's if: lets mek own it on a pull request" "$(has "$j" "contains(format(',{0},', vars.MEK_JOBS), ',$j,')" && has "$j" "contains(format(',{0},', vars.MEK_JOBS), ',all,')" && echo ok || echo missing)"
done
# The jobs mek-route waits for: ci.yml holds each back until mek-route is done, and starts it unless mek answered.
while read -r j; do
  check "$j waits for mek-route" "$(grep -qE '^    needs: (\[mac-route, mek-route\]|mek-route)$' <<<"$(block "$j")" && has "$j" "if: \${{ !cancelled() && !contains(needs.mek-route.outputs.done, ',$j,')" && echo ok || echo missing)"
done < <(sed -n 's/^routed=(\(.*\))$/\1/p' "$here/mek-route.sh" | tr ' ' '\n')
while read -r j; do
  check "$j waits for checks-host, which starts when MEK_JOBS names it" "$(grep -qE '^    needs: checks-host$' <<<"$(block "$j")" && has "$j" "if: \${{ !cancelled() && !contains(needs.checks-host.outputs.done, ',$j,')" && has checks-host "contains(format(',{0},', vars.MEK_JOBS), ',$j,')" && has checks-host 'MEK_ROUTE: checks' && echo ok || echo missing)"
done < <(sed -n 's/^routed_checks=(\(.*\))$/\1/p' "$here/mek-route.sh" | tr ' ' '\n')
check "ci-ok verifies the jobs mek-route held back" "$(has ci-ok 'bash scripts/ci/mek-route.sh --verify' && has ci-ok '            scripts/ci/mek-route.sh' && echo ok || echo missing)"
filter="contains(format(',{0},', inputs.jobs || github.event.client_payload.jobs), ',%s,')"
for j in checks script-tests linux-lint linux linux-tls-off linux-coverage ondevice-android host-app kvm-arm64-smoke mac-cross-lint windows-cross-lint wasm lint-test lint-intel emu-release windows windows-openh264; do
  # shellcheck disable=SC2059
  check "$j's if: has the dispatch filter" "$(has "$j" "$(printf "$filter" "$j")" && echo ok || echo missing)"
done
lt=$(block lint-test | grep -E '^    if:')
check "lint-test's if: excludes a push" "$([[ $lt == *"github.event_name != 'push'"* ]] && echo ok || echo no)"
check "lint-test's if: reads the scopes the plan reads, and not on a push" "$(
  [[ $(grep -o 'outputs\.[a-z_]*' <<<"$lt" | sort -u | tr '\n' ' ') == "outputs.desktop_mac outputs.mac outputs.ondevice outputs.pr_mac outputs.streaming_mac " ]] && echo ok || echo "$lt"
)"
for j in lint-intel emu-release; do
  check "$j's if: is schedule or a dispatch" "$(has "$j" "github.event_name == 'schedule' || github.event_name == 'workflow_dispatch' || github.event_name == 'repository_dispatch'" && echo ok || echo no)"
done
check "ci-ok takes mek's lockRules check on a pull request" "$(has ci-ok 'bash scripts/ci/mek-check.sh lockRules' && has ci-ok 'checks: read' && echo ok || echo no)"
check "ci-ok runs lock-rules itself when mek posts nothing" "$(has ci-ok "steps.mek-lock-rules.outputs.result == 'none'" && has ci-ok 'lock-rules stale --lock desktop/Cargo.lock --with Cargo.lock' && echo ok || echo no)"
# ci-ok's own time (#3309): mek posts one `mek` check, after its whole pipeline, never `mek / lockRules`, so ci-ok
# reads once instead of waiting a minute for it, and does the lock-rules work only for a pull request that changes a lock file.
check "ci-ok reads mek's lockRules check once, not for a minute" "$(has ci-ok 'MEK_WAIT: 0' && has ci-ok 'MEK_WAIT: 3300' && echo ok || echo no)"
check "ci-ok checks lock files only when the pull request changes one" "$(has ci-ok 'id: lock-files' && has ci-ok "if: steps.lock-files.outputs.changed == 'true'" && has ci-ok 'git diff-tree -r --no-renames --name-only HEAD^1 HEAD -- Cargo.lock desktop/Cargo.lock player/Cargo.lock tear/Cargo.lock website/Cargo.lock' && echo ok || echo no)"
check "windows reads the windows scope" "$(has windows "needs.runner-scope.outputs.windows == 'true'" && echo ok || echo no)"
check "runner-scope has no if:" "$(no_if runner-scope && echo ok)"
check "mac-route has no if:" "$(no_if mac-route && echo ok)"
check "runner-scope exposes the plan" "$(grep -qF "plan: \${{ steps.plan.outputs.plan }}" "$ci" && echo ok || echo no)"
check "ci-ok pins ci-verdict's checksum and fails closed" "$(has ci-ok 'CI_VERDICT_SHA256: 015bd6df' && has ci-ok 'set -euo pipefail' && echo ok || echo no)"
check "ci-ok no longer accepts every skip" "$(! has ci-ok 'success | skipped' && echo ok || echo still-loops)"

# 4. The verdict, when ci-verdict is installed (CI's ci-ok downloads it; this test never does).
if command -v ci-verdict >/dev/null; then
  work=$(mktemp -d)
  trap 'rm -rf "$work"' EXIT
  plan pull_request "" "$none" >"$work/plan.json"
  needs() { # the plan's jobs all `success`, `$1` set to `$2`
    jq -c --arg j "$1" --arg r "$2" '.checks | with_entries(.value = {result: "success"}) | if $j != "" then .[$j].result = $r else . end' "$work/plan.json"
  }
  verdict() { ci-verdict result --plan "$work/plan.json" --needs "$work/needs.json" >/dev/null 2>&1 && echo green || echo red; }
  needs "" "" >"$work/needs.json"
  # A docs-only change: lint-test, windows, lint-intel and emu-release planned off, so skipped is green.
  jq -c 'with_entries(if .key as $k | ["lint-test","windows","windows-openh264","lint-intel","emu-release"] | index($k) then .value.result = "skipped" else . end)' "$work/needs.json" >"$work/n2.json"
  mv "$work/n2.json" "$work/needs.json"
  check "docs-only is green" "$([[ $(verdict) == green ]] && echo ok || echo red)"
  needs kvm-arm64-smoke skipped >"$work/needs.json"
  jq -c 'with_entries(if .key as $k | ["lint-test","windows","windows-openh264","lint-intel","emu-release"] | index($k) then .value.result = "skipped" else . end)' "$work/needs.json" >"$work/n2.json"
  mv "$work/n2.json" "$work/needs.json"
  check "kvm-arm64-smoke skipped by a wrong if: is red" "$([[ $(verdict) == red ]] && echo ok || echo green)"
else
  echo "skip: ci-verdict is not installed; the verdict step is checked by the pull request's own ci-ok"
fi
exit "$fail"
