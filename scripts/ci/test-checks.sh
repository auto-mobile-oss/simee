#!/usr/bin/env bash
# scripts/ci/checks.sh (#3309), the `checks` job's checks in lanes:
# 1. No check was lost: every command the job ran as its own step before they moved into the script
#    is a step of it (the list below is that job's steps, in order), ci.yml's `checks` and
#    `script-tests` jobs run the script's lanes between them, once each, and none of the commands as a
#    step of their own.
# 2. On a fixture of steps: the lanes run at the same time, a failing step is named with its lane and
#    its output while the steps after it still run, and the exit status is 1; all passing is 0.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
script=$here/checks.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-checks.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}

# 1. What the job ran before, one command per line (ci.yml before #3309), and what was added since.
before=(
  'python3 scripts/ci-scope.py check'
  'python3 scripts/check-map.py'
  'scripts/test-repo-rules.sh'
  'scripts/repo-rules.sh'
  'scripts/test-check-feature-unification.sh'
  'python3 -I scripts/check-feature-unification.py'
  'scripts/test-check-rustdoc-fresh.sh'
  'python3 -I scripts/check-rustdoc-fresh.py'
  'python3 scripts/check-porting-map.py'
  'python3 -I scripts/check-fixture-provenance.py'
  'python3 -I -m unittest discover -s clients/python/tests'
  'cargo fmt --all --check'
  'rustfmt --check --edition 2024 desktop/src/main.rs'
  'rustfmt --check --edition 2024 tear/src/main.rs'
  'cargo metadata --locked --format-version 1 --manifest-path desktop/Cargo.toml > /dev/null'
  'cargo metadata --locked --format-version 1 --manifest-path website/Cargo.toml > /dev/null'
  'cargo metadata --locked --format-version 1 --manifest-path tear/Cargo.toml > /dev/null'
  'scripts/lint.sh --require shellcheck shfmt typos actionlint yamllint'
  'bash scripts/script-tests.sh'
  # Added since.
  'scripts/lint.sh --require cmd-enum'
  'scripts/x86-coherence-mistakes.sh --check'
  'scripts/go-client.sh --require'
  'scripts/python-client.sh --require'
  'python3 -I scripts/check-package-files.py'
  "node --test 'player/test/*.test.mjs'"
  'rustfmt --check --edition 2024 player/core-web/src/lib.rs player/scene/src/lib.rs player/scene-web/src/lib.rs'
  'cargo metadata --locked --format-version 1 --manifest-path player/Cargo.toml > /dev/null'
  'bash scripts/host-art/test-dex-names.sh'
  'crates/sim-android/native/build.sh --check'
  'scripts/check-specs.sh'
)
listed=$(bash "$script" --list | cut -f3)
missing=""
for c in "${before[@]}"; do
  grep -qF -- "$c" <<<"$listed" || missing="$missing [$c]"
done
check "every check the job ran before is a step of checks.sh${missing:+ (missing:$missing)}" "$([ -z "$missing" ] && echo ok)"
check "the list has no step the job didn't run before (${#before[@]} commands, $(($(wc -l <<<"$listed"))) steps)" "$([ "$(wc -l <<<"$listed")" -eq "${#before[@]}" ] && echo ok)"
check "the script tests run strict, four at once" "$(grep -q 'SCRIPT_TESTS_STRICT=1 SCRIPT_TESTS_JOBS=4 bash scripts/script-tests.sh' <<<"$listed" && echo ok)"
ci=$root/.github/workflows/ci.yml
block() { awk -v j="  $1:" '$0 == j { on = 1; print; next } on && /^  [a-z][a-z0-9-]*:$/ { exit } on' "$ci"; }
checks_job=$(block checks)
script_job=$(block script-tests)
check "ci.yml's checks job runs the lint, repo, clients, fmt and locks lanes once" "$([ "$(grep -c 'run: bash scripts/ci/checks.sh lint repo clients fmt locks$' <<<"$checks_job")" = 1 ] && echo ok)"
check "ci.yml's script-tests job runs the script and dex lanes once" "$([ "$(grep -c 'run: bash scripts/ci/checks.sh script dex$' <<<"$script_job")" = 1 ] && echo ok)"
lanes=$(bash "$script" --list | cut -f1 | sort -u | tr '\n' ' ')
named=$(grep -ho 'checks.sh [a-z ]*$' <<<"$checks_job$script_job" | sed 's/^checks.sh //' | tr ' ' '\n' | sort -u | tr '\n' ' ')
check "the two jobs together run every lane ($lanes), none twice" "$([ "$lanes" = "$named" ] && [ "$(grep -ho 'checks.sh [a-z ]*$' <<<"$checks_job$script_job" | sed 's/^checks.sh //' | tr ' ' '\n' | wc -l)" -eq "$(wc -w <<<"$lanes")" ] && echo ok)"
leftover=$(grep -E '^ +- run: (python3|scripts/|cargo fmt|rustfmt|cargo metadata)|scripts/lint.sh --require|script-tests.sh' <<<"$checks_job$script_job" | grep -v '^ *#' || true)
check "neither job has a check step of its own${leftover:+: $leftover}" "$([ -z "$leftover" ] && echo ok)"
check "both jobs install the same tools (the lint-tools action)" "$([ "$(grep -c 'uses: ./.github/actions/lint-tools' <<<"$checks_job$script_job")" = 2 ] && echo ok)"
host_job=$(block checks-host)
check "checks-host runs the lanes mek has no function for, and the links" "$(grep -q 'run: bash scripts/ci/checks.sh repo dex$' <<<"$host_job" && grep -q 'uses: lycheeverse/lychee-action@' <<<"$host_job" && echo ok)"
# A new step in a lane mek answers must be one mek runs too: these are what the `checks-*` reports and `script-tests` cover.
mek_steps=$(bash "$script" --list | awk -F'\t' '$1 != "repo" && $1 != "dex" { print $2 }' | sort | paste -sd, -)
check "the lanes checks-host leaves out hold only what mek runs ($mek_steps)" "$([ "$mek_steps" = "cargo fmt,desktop lockfile,go client,lint.sh,player lockfile,python client lint,python client tests,rustfmt desktop,rustfmt player,rustfmt tear,script tests,tear lockfile,website lockfile" ] && echo ok)"
okneeds=$(sed -n '/^  ci-ok:/,$p' "$ci" | grep -m1 '^    needs:')
check "ci-ok waits for both jobs" "$([[ $okneeds == *'checks-host, checks, script-tests'* ]] && echo ok)"

# 2. A fixture: two lanes that wait for each other, so they pass only if they run at the same time.
cat >"$work/steps.txt" <<STEPS
a|a1|touch $work/a1; for i in \$(seq 100); do [ -e $work/b1 ] && exit 0; sleep 0.1; done; exit 1
a|a2-fails|echo output-of-a2; exit 3
a|a3-after|touch $work/a3
b|b1|touch $work/b1; for i in \$(seq 100); do [ -e $work/a1 ] && exit 0; sleep 0.1; done; exit 1
STEPS
out=$(CHECKS_STEPS_FILE=$work/steps.txt bash "$script" 2>&1)
rc=$?
check "a failing step makes the exit status 1" "$([ "$rc" = 1 ] && echo ok)"
check "the lanes run at the same time (each waits for the other's step)" "$(grep -q 'ok .*a1' <<<"$out" && grep -q 'ok .*b1' <<<"$out" && echo ok)"
check "the failure is named with its lane" "$(grep -q '^checks: FAILED: a: a2-fails' <<<"$out" && echo ok)"
check "the failure's output is in the log" "$(grep -q 'output-of-a2' <<<"$out" && grep -q 'rerun: echo output-of-a2' <<<"$out" && echo ok)"
check "the step after a failure still runs" "$([ -e "$work/a3" ] && grep -q 'ok .*a3-after' <<<"$out" && echo ok)"
check "an error annotation names the step" "$(grep -q '^::error title=checks: a::a2-fails failed' <<<"$out" && echo ok)"
check "each lane is its own log group" "$([ "$(grep -c '^::group::checks: ' <<<"$out")" = 2 ] && echo ok)"
printf 'a|x|true\nb|y|true\n' >"$work/pass.txt"
out=$(CHECKS_STEPS_FILE=$work/steps.txt bash "$script" b 2>&1)
rc=$?
check "naming a lane runs only that lane (b: passes, a's failure isn't run)" "$([ $rc = 0 ] && grep -q 'ok .*b1' <<<"$out" && ! grep -q 'a2-fails' <<<"$out" && echo ok)"
out=$(CHECKS_STEPS_FILE=$work/steps.txt bash "$script" nope 2>&1)
rc=$?
check "an unknown lane is a usage error (2)" "$([ $rc = 2 ] && grep -q 'no lane nope' <<<"$out" && echo ok)"
check "all steps passing is exit 0" "$(CHECKS_STEPS_FILE=$work/pass.txt bash "$script" >/dev/null 2>&1 && echo ok)"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
