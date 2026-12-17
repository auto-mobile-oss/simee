#!/usr/bin/env bash
# Tests for scripts/automobile-method-steps.sh (#3466): a step passes only when simee's call trace
# shows each named method ran (on the named path) and the gate log gained nothing; an unknown
# AutoMobile tool is `missing`; a failed call, an escaped adb call, a method simee never ran and a
# trace line from before the step all fail; `{user}` comes from the create call's output.
#
#   scripts/test-automobile-method-steps.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=automobile-method-steps.sh
. "$here/automobile-method-steps.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-automobile-method-steps.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
fails=0
expect() { # description, want, got
  if [ "$2" = "$3" ]; then
    echo "ok   $1"
  else
    echo "FAIL $1: want [$2], got [$3]"
    fails=$((fails + 1))
  fi
}

out=$work/out
trace=$work/trace.jsonl
gate=$work/gate.log
echo '{"ok":true}' >"$out"
: >"$gate"
printf '%s\n' '{"method":"ime","device":"emulator-5554","ms":40.0,"ok":true,"backend_used":"native"}' >"$trace"

expect "a method in the trace passes" pass "$(method_step_verdict ime 0 "$out" "$trace" 0 "$gate" 0)"
expect "a trace line from before the step doesn't count" "fail: AutoMobile didn't call simee's ime" \
  "$(method_step_verdict ime 0 "$out" "$trace" 1 "$gate" 0)"
expect "no trace file at all fails" "fail: AutoMobile didn't call simee's ime" \
  "$(method_step_verdict ime 0 "$out" "$work/none.jsonl" 0 "$gate" 0)"
expect "every method named must be there" "fail: AutoMobile didn't call simee's notification_policy" \
  "$(method_step_verdict ime,notification_policy 0 "$out" "$trace" 0 "$gate" 0)"

printf '%s\n' '{"method":"observe","device":"booted","ms":9.0,"ok":true,"backend_used":"native"}' >"$trace"
expect "a required path that didn't run fails" "fail: simee's observe ran on native, not stock" \
  "$(method_step_verdict observe@stock 0 "$out" "$trace" 0 "$gate" 0)"
printf '%s\n' '{"method":"observe","device":"booted","ms":9.0,"ok":true,"backend_used":"stock"}' >>"$trace"
expect "the required path passes" pass "$(method_step_verdict observe@stock 0 "$out" "$trace" 0 "$gate" 0)"

printf '%s\n' '{"method":"settings","device":"booted","ms":3.0,"ok":false}' >"$trace"
expect "a failed simee call doesn't count" "fail: AutoMobile didn't call simee's settings" \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "$gate" 0)"

printf '%s\n' '{"method":"settings","device":"booted","ms":3.0,"ok":true}' >"$trace"
printf '%s\n' '{"tool":"adb","argv":["shell","settings","get"],"cwd":"/","parent":"bun"}' >"$gate"
expect "an adb call during the step fails, even with the method traced" "fail: escaped to adb" \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "$gate" 0)"
expect "an adb call from before the step doesn't count" pass \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "$gate" 1)"
expect "no gate log skips the escape check" pass "$(method_step_verdict settings 0 "$out" "$trace" 0 "" 0)"

# A trace line must name the step's device: another device's call doesn't pass it.
printf '%s\n' '{"method":"settings","device":"emulator-5556","ms":3.0,"ok":true}' >"$trace"
expect "another device's trace line doesn't pass" "fail: AutoMobile didn't call simee's settings" \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "" 0 emulator-5554)"
printf '%s\n' '{"method":"settings","device":"emulator-5554","ms":3.0,"ok":true}' >>"$trace"
expect "the step's own device passes beside another's" pass \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "" 0 emulator-5554)"
printf '%s\n' '{"method":"settings","device":"booted","ms":3.0,"ok":true}' >"$trace"
expect "a booted line passes for any device" pass \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "" 0 emulator-5554)"

# The PIN fallback runs simee's own screen-lock clear, naming the device and the known PIN.
fake=$work/simee
printf '#!/bin/sh\necho "$@" >"%s/lock.args"\n' "$work" >"$fake"
chmod +x "$fake"
method_step_clear_lock "$fake" emulator-5554
expect "the PIN fallback clears the lock on the device" "screen-lock emulator-5554 --none --old 7391" "$(cat "$work/lock.args" 2>/dev/null)"
method_step_clear_lock "$work/missing-simee" emulator-5554
expect "a failing fallback doesn't abort" 0 "$?"

echo 'Error: Unknown tool: pressKey' >"$out"
expect "an unknown AutoMobile tool is missing" "missing: AutoMobile has no tool for this step (pressKey)" \
  "$(method_step_verdict key 1 "$out" "$trace" 0 "$gate" 1)"
echo 'error: the device refused' >"$out"
expect "a failed tool call fails" "fail: the AutoMobile tool call failed (exit 3)" \
  "$(method_step_verdict settings 3 "$out" "$trace" 0 "$gate" 1)"

printf '$ users --action create\n{"userId": 11, "name": "simee-harness"}\n' >"$out"
expect "the user id comes from the create call" 11 "$(method_step_user "$out")"
printf 'created userId=12\n' >"$out"
expect "a key=value user id works too" 12 "$(method_step_user "$out")"

# Every row names at least one method and one tool call, and every method is one simee has (a row
# of docs/api/methods/, one generated page per method).
method_dir=$here/../docs/api/methods
for row in "${method_steps[@]}"; do
  ms=${row%%|*}
  calls=${row#*|}
  expect "row '$ms' has tool calls" yes "$([ -n "$calls" ] && [ "$calls" != "$row" ] && echo yes || echo no)"
  IFS=, read -r -a names <<<"$ms"
  for m in "${names[@]}"; do
    m=${m%@*}
    expect "'$m' is in simee's method table" yes "$([ -f "$method_dir/$m.md" ] && echo yes || echo no)"
  done
done

[ "$fails" -eq 0 ] && echo "all passed"
exit "$fails"
