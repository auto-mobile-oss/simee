#!/usr/bin/env bash
# Tests for scripts/automobile-method-steps.sh (#3466): a step passes only when simee's call trace
# shows each named method ran (on the named path) and the gate log gained nothing; a failed call,
# an escaped adb call, a method simee never ran and a trace line from before the step all fail; a
# read-back matches only the line it names.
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
expect "a trace line from before the step doesn't count" "fail: the trace has no ok ime call" \
  "$(method_step_verdict ime 0 "$out" "$trace" 1 "$gate" 0)"
expect "no trace file at all fails" "fail: the trace has no ok ime call" \
  "$(method_step_verdict ime 0 "$out" "$work/none.jsonl" 0 "$gate" 0)"
expect "every method named must be there" "fail: the trace has no ok notification_policy call" \
  "$(method_step_verdict ime,notification_policy 0 "$out" "$trace" 0 "$gate" 0)"

printf '%s\n' '{"method":"observe","device":"booted","ms":9.0,"ok":true,"backend_used":"native"}' >"$trace"
expect "a required path that didn't run fails" "fail: simee's observe ran on native, not stock" \
  "$(method_step_verdict observe@stock 0 "$out" "$trace" 0 "$gate" 0)"
printf '%s\n' '{"method":"observe","device":"booted","ms":9.0,"ok":true,"backend_used":"stock"}' >>"$trace"
expect "the required path passes" pass "$(method_step_verdict observe@stock 0 "$out" "$trace" 0 "$gate" 0)"

printf '%s\n' '{"method":"settings","device":"booted","ms":3.0,"ok":false}' >"$trace"
expect "a failed simee call doesn't count" "fail: the trace has no ok settings call" \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "$gate" 0)"

printf '%s\n' '{"method":"settings","device":"booted","ms":3.0,"ok":true}' >"$trace"
printf '%s\n' '{"tool":"adb","argv":["shell","settings","get"],"cwd":"/","parent":"bun"}' >"$gate"
expect "an adb call during the step fails, even with the method traced" "fail: escaped to adb" \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "$gate" 0)"
printf '%s\n' '{"tool":"xcrun","argv":["simctl","list"],"cwd":"/","parent":"bun src/index.ts --daemon-mode --daemon-socket-path=x"}' >"$gate"
expect "AutoMobile's daemon polling in the background doesn't fail the step" pass \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "$gate" 0)"
printf '%s\n' '{"tool":"adb","argv":["shell","settings","get"],"cwd":"/","parent":"simee settings emulator-5554 get system x"}' >>"$gate"
expect "but the step's own adb call beside it does" "fail: escaped to adb" \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "$gate" 0)"
printf '%s\n' '{"tool":"adb","argv":["shell","settings","get"],"cwd":"/","parent":"bun"}' >"$gate"
expect "an adb call from before the step doesn't count" pass \
  "$(method_step_verdict settings 0 "$out" "$trace" 0 "$gate" 1)"
expect "no gate log skips the escape check" pass "$(method_step_verdict settings 0 "$out" "$trace" 0 "" 0)"

# A trace line must name the step's device: another device's call doesn't pass it.
printf '%s\n' '{"method":"settings","device":"emulator-5556","ms":3.0,"ok":true}' >"$trace"
expect "another device's trace line doesn't pass" "fail: the trace has no ok settings call" \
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

echo 'error: the device refused' >"$out"
expect "a failed call fails" "fail: a simee call failed (exit 3)" \
  "$(method_step_verdict settings 3 "$out" "$trace" 0 "$gate" 1)"
# A read-back matches a line of the previous call's output, and only that.
printf 'bundle_id: com.android.settings\npid: 7\n' >"$out"
expect "a read-back that matches a line passes" yes "$(method_step_expect '^bundle_id: com.android.settings$' "$out" && echo yes || echo no)"
expect "one that matches no line fails" no "$(method_step_expect '^bundle_id: com.android.launcher$' "$out" && echo yes || echo no)"
expect "an anchored one doesn't match part of a line" no "$(method_step_expect '^pid$' "$out" && echo yes || echo no)"

# Every row names at least one method and one call, every simee call names the step's device, and
# every method is one simee has (a row
# of docs/api/methods/, one generated page per method).
method_dir=$here/../docs/api/methods
for row in "${method_steps[@]}" "${foldable_method_steps[@]}"; do
  ms=${row%%|*}
  calls=${row#*|}
  expect "row '$ms' has calls" yes "$([ -n "$calls" ] && [ "$calls" != "$row" ] && echo yes || echo no)"
  rest=$calls
  while [ -n "$rest" ]; do
    call=${rest%% ;; *}
    if [ "$call" = "$rest" ]; then rest=; else rest=${rest#* ;; }; fi
    [[ "$call" == expect\ * ]] && continue
    expect "'$call' runs on the step's device" yes "$([[ "$call" == *'{device}'* ]] && echo yes || echo no)"
  done
  IFS=, read -r -a names <<<"$ms"
  for m in "${names[@]}"; do
    m=${m%@*}
    expect "'$m' is in simee's method table" yes "$([ -f "$method_dir/$m.md" ] && echo yes || echo no)"
  done
done

[ "$fails" -eq 0 ] && echo "all passed"
exit "$fails"
