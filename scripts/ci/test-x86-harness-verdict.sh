#!/usr/bin/env bash
# Tests for x86-harness-verdict.py (#4823): a failure passes only when the list has the step for this
# form factor and its log matches (every failed call of a step, and what the guest had in front where the
# row says so); another reason, another form factor, a listed step that passes and a
# row for a step that never ran all fail; and the committed list reads for every form factor.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-x86-harness-verdict.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
fails=0
logs=$work/logs
mkdir "$logs"
# coverage <step>=<result>...: the harness's coverage.tsv.
coverage() {
  printf 'tool\tresult\tms\tescaped\n' >"$logs/coverage.tsv"
  local s
  for s in "$@"; do printf '%s\t%s\t12\t0\n' "${s%=*}" "${s##*=}" >>"$logs/coverage.tsv"; done
}
# check <description> <want exit> <text the output must have> [form factor]
check() {
  local got=0 out
  out=$(python3 -I "$here/x86-harness-verdict.py" "${4:-tv}" "$logs" "$work/list" --result "$work/result.tsv" --markdown "$work/md" 2>&1) || got=$?
  if [ "$got" = "$2" ] && grep -qF -- "$3" <<<"$out"; then
    echo "ok   $1"
  else
    printf 'FAIL %s: exit %s, want %s with [%s]:\n%s\n' "$1" "$got" "$2" "$3" "$out"
    fails=$((fails + 1))
  fi
}

printf '# a comment\n\ntv,watch\trotate --to x\talways\tis not supported\ta fixed display\ntv\tsimee:users,launch\tsometimes\texpect .*: no match\ta slow start\n' >"$work/list"
echo 'Error: rotate is not supported on Android TV' >"$logs/fail-rotate___to_x.log"
echo 'expect ^1$: no match' >"$logs/method-users_launch.out"
coverage 'observe=pass' 'rotate --to x=fail' 'simee:users,launch=fail'
check "expected failures pass" 0 "3 steps: 1 pass, 2 expected failures, 0 new failures"
check "the result row" 0 "" && grep -qx "$(printf 'tv\t-\t-\t3\t1\t2\t0\tpass')" "$work/result.tsv" || fails=$((fails + 1))
check "the same failure on a form factor the list doesn't name is new" 1 "::error::phone: NEW: rotate --to x" phone
coverage 'observe=pass' 'rotate --to x=fail' 'simee:users,launch=pass'
check "a step that fails sometimes may pass" 0 "2 pass, 1 expected failures"
coverage 'observe=pass' 'rotate --to x=pass' 'simee:users,launch=pass'
check "a step that always fails and passed is an error" 1 "FIXED: rotate --to x: delete its row"
coverage 'observe=pass' 'simee:users,launch=pass'
check "a row whose step never ran is an error" 1 "STALE: rotate --to x"
coverage 'observe=not run' 'rotate --to x=fail' 'simee:users,launch=pass'
check "a step that didn't run is new" 1 "NEW: observe: not run"
echo 'Error: device offline' >"$logs/fail-rotate___to_x.log"
coverage 'observe=pass' 'rotate --to x=fail' 'simee:users,launch=pass'
check "a listed step that fails for another reason is new" 1 "NEW: rotate --to x: Error: device offline"
echo 'Error: rotate is not supported on Android TV' >"$logs/fail-rotate___to_x.log"
coverage 'observe=pass' 'rotate --to x=fail' 'simee:users,launch=pass'
check "an expected failure shows its error" 0 "a fixed display: Error: rotate is not supported on Android TV"

# A step of several calls: the row is for the first call only.
printf 'tv\tsimee:app_ops,policy\tsometimes\treads default after\tthe image resets it\n' >"$work/list"
ops=$logs/method-app_ops_policy.out
coverage 'simee:app_ops,policy=fail'
printf '%s\n' '$ simee app-ops deny' 'Error: reads default after setting it' 'call failed: exit 1' 'expect "mode": "deny": no match' '$ simee policy' '{}' 'expect "dnd": ok' >"$ops"
check "a step whose one listed call failed is expected" 0 "the image resets it: Error: reads default after setting it"
printf '%s\n' '$ simee app-ops deny' 'Error: reads default after setting it' 'call failed: exit 1' '$ simee policy' 'Error: no such method' 'call failed: exit 1' >"$ops"
check "another failed call in the same step is new" 1 "NEW: simee:app_ops,policy: Error: no such method"
printf '%s\n' '$ simee app-ops deny' 'Error: reads default after setting it' 'call failed: exit 1' '$ simee policy' '{}' 'expect "dnd": no match' >"$ops"
check "a missed read-back of another call is new" 1 'NEW: simee:app_ops,policy: expect "dnd": no match'
printf '%s\n' '$ simee app-ops deny' 'reads default after setting it' >"$ops"
check "a step that failed with no failed call is new" 1 "NEW: simee:app_ops,policy"

# A row that wants the screen open.
printf 'tv\ttray\talways\tremained closed\tnot seen\tResumedActivity.*Panel\n' >"$work/list"
coverage 'tray=fail'
echo 'Error: the tray remained closed' >"$logs/fail-tray.log"
check "a screen the guest says nothing about is new" 1 "in front: nothing"
printf 'mCurrentFocus=Window{1 u0 a/.Home}\n  ResumedActivity: a/.Home\n' >"$logs/fail-tray.front"
check "a screen that didn't open is new" 1 "doesn't have /ResumedActivity.*Panel/ in front: mCurrentFocus=Window{1 u0 a/.Home}"
printf 'mCurrentFocus=Window{1 u0 a/.Panel}\n  ResumedActivity: a/.Panel\n' >"$logs/fail-tray.front"
check "a screen that is open is expected" 0 "1 expected failures"
coverage
check "no steps is an error" 1 "no steps"
printf 'tv\trotate\talways\ta fixed display\n' >"$work/list"
check "a row with a missing field is an error" 1 "list:1: want"

coverage 'observe=pass'
cp "$here/x86-harness-expected.tsv" "$work/list"
for ff in phone tablet foldable tv watch auto; do
  check "the committed list reads for $ff" 1 "1 steps: 1 pass, 0 expected failures, 0 new failures" "$ff"
done

[ "$fails" -eq 0 ] && echo "all passed"
exit "$fails"
