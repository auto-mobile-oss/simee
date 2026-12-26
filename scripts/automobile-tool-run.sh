# shellcheck shell=bash
# Runs a list of AutoMobile tools for the harnesses and decides each one's result. Source this file
# after automobile-daemon.sh.
#
# A row of <logs>/coverage.tsv is `tool, result, ms, escaped`, where result is one of
#   pass      the call succeeded and, under the gate, no adb or Apple tool call was made meanwhile
#   escaped   the call succeeded, but something reached for adb, simctl, devicectl, xctrace or an
#             xcodebuild test while it ran: not a pass
#   session only   --gate-record only: the call made no such call itself, but the device session it
#             ran on was acquired through them, so it says nothing about a run without them: not a pass
#   fail      the call failed
#   not run   the tool never ran (no device session): not a pass
# and `escaped` is how many of those calls the gate logged during it. Only `pass` counts as passing.

# gate_step <name>: names what is running for the shims (scripts/automobile-gate.sh). No gate, no effect.
gate_step() {
  [ -n "${SIMEE_GATE_STEP_FILE:-}" ] || return 0
  printf '%s' "$1" >"$SIMEE_GATE_STEP_FILE"
}

# Lines in a file, 0 when it doesn't exist or has no name.
gate_lines() {
  if [ -n "${1:-}" ] && [ -f "$1" ]; then wc -l <"$1" | tr -d ' '; else echo 0; fi
}

# gate_daemon_started: AutoMobile's daemon is one of the things the gate keeps out (#2489), and its
# CLI has no way to run without one, so a gated run records it as an escape (its
# MCP server has a mode without one, --direct, which the harness does not use).
gate_daemon_started() {
  [ -n "${SIMEE_GATE_LOG:-}" ] || return 0
  printf '{"tool":"auto-mobile","argv":["--daemon","start"],"cwd":"","parent":"harness","step":"(daemon)"}\n' >>"$SIMEE_GATE_LOG"
}

# gate_idle <seconds>: with a device held and no tool running, let AutoMobile's own polling show
# itself, so the report can tell it from what a tool asked for.
gate_idle() {
  [ -n "${SIMEE_GATE_LOG:-}" ] || return 0
  gate_step "(idle)"
  sleep "$1"
  gate_step ""
}

# gate_settle: wait (5 s at most) until the gate log has been still for half a second, so a call a
# tool leaves running in the daemon counts against that tool and not the next one.
gate_settle() {
  [ -n "${SIMEE_GATE_LOG:-}" ] || return 0
  local before now i
  before=$(gate_lines "$SIMEE_GATE_LOG")
  for ((i = 0; i < 10; i++)); do
    sleep 0.5
    now=$(gate_lines "$SIMEE_GATE_LOG")
    [ "$now" != "$before" ] || return 0
    before=$now
  done
}

# am_tool_verdict <exit status> <escaped calls> [gate mode]: one tool's result.
am_tool_verdict() {
  if [ "$1" -ne 0 ]; then
    echo fail
  elif [ "$2" -gt 0 ]; then
    echo escaped
  elif [ "${3:-}" = record ]; then
    echo "session only"
  else
    echo pass
  fi
}

# Wall time in ms: bash 5's EPOCHREALTIME, else perl (a few ms of its own startup).
now_ms() {
  if [ -n "${EPOCHREALTIME:-}" ]; then
    local t=${EPOCHREALTIME/[.,]/}
    echo $((t / 1000))
  else
    perl -MTime::HiRes=time -e 'printf "%d\n", time * 1000'
  fi
}

am_coverage_start() {
  pass=0 fail=0 escaped=0 session_only=0 not_run=0
  # shellcheck disable=SC2154 # the harness that sources this sets log
  printf 'tool\tresult\tms\tescaped\n' >"$log/coverage.tsv"
}

# The Android device as a failed tool left it, for HARNESS_FAIL_SHOT=<serial>: <base>.front, the guest's own
# word on what it shows (the focused window, the resumed activity, the visible windows), and <base>.png.
#   am_fail_shot <serial> <base>
am_fail_shot() {
  "${ADB:-adb}" -s "$1" shell 'dumpsys window displays | grep -E "mCurrentFocus|mFocusedApp"
    dumpsys activity activities | grep ResumedActivity
    dumpsys window visible | grep "Window #"' </dev/null 2>&1 | tr -d '\r' >"$2.front" || true
  "${ADB:-adb}" -s "$1" exec-out 'screencap -p 2>/dev/null' </dev/null >"$2.png" 2>/dev/null || true
}

# am_stale_frame <exit status> <output>: whether AutoMobile refused the call because the screen changed after
# the last observe. It refuses before it touches the device, and says to observe and try again.
am_stale_frame() {
  [ "$1" -ne 0 ] && [[ "$2" == *"Stale frame context"*"observe a fresh frame before retrying"* ]]
}

# am_run_tools <session uuid> <tool line...>: a line is the tool's name, then its arguments, split on
# spaces. With no session (acquiring the device failed) every line is `not run`. HARNESS_ONLY=<regex>
# runs just the matching lines. A call refused for a stale frame is made once more after an observe, and
# its line says so: a launcher that is still settling can change the screen between two steps. Needs $log
# and am_coverage_start; adds to pass, fail, escaped, session_only and not_run.
am_run_tools() {
  local session=$1 line out rc t0 ms before calls result again
  local -a argv
  shift
  for line in "$@"; do
    if [ -n "${HARNESS_ONLY:-}" ] && ! [[ "$line" =~ $HARNESS_ONLY ]]; then continue; fi
    if [ -z "$session" ]; then
      not_run=$((not_run + 1))
      printf '%-40s not run\n' "$line"
      printf '%s\tnot run\t0\t0\n' "$line" >>"$log/coverage.tsv"
      continue
    fi
    read -r -a argv <<<"$line"
    gate_step "$line"
    before=$(gate_lines "${SIMEE_GATE_LOG:-}")
    t0=$(now_ms)
    rc=0
    again=
    out=$(am --session-uuid "$session" "${argv[@]}" 2>&1) || rc=$?
    if am_stale_frame "$rc" "$out"; then
      again="  again after a stale frame"
      am --session-uuid "$session" observe >/dev/null 2>&1 || true
      rc=0
      out=$(am --session-uuid "$session" "${argv[@]}" 2>&1) || rc=$?
    fi
    ms=$(($(now_ms) - t0))
    gate_settle
    calls=$(($(gate_lines "${SIMEE_GATE_LOG:-}") - before))
    gate_step ""
    result=$(am_tool_verdict "$rc" "$calls" "${SIMEE_GATE_MODE:-}")
    case $result in
      pass) pass=$((pass + 1)) ;;
      escaped) escaped=$((escaped + 1)) ;;
      "session only") session_only=$((session_only + 1)) ;;
      *)
        fail=$((fail + 1))
        echo "$out" | tail -8 >"$log/fail-$(printf '%s' "$line" | tr -c 'A-Za-z0-9' _).log"
        [ -z "${HARNESS_FAIL_SHOT:-}" ] || am_fail_shot "$HARNESS_FAIL_SHOT" "$log/fail-$(printf '%s' "$line" | tr -c 'A-Za-z0-9' _)"
        ;;
    esac
    printf '%-40s %s %6d ms%s%s\n' "$line" "$result" "$ms" "$again" "$([ "$calls" -eq 0 ] || echo "  $calls escaped")"
    printf '%s\t%s\t%s\t%s\n' "$line" "$result" "$ms" "$calls" >>"$log/coverage.tsv"
  done
}

# The totals in words; succeeds only when every tool passed.
am_coverage_end() {
  echo "== AutoMobile tools: $pass passed, $escaped escaped, $fail failed, $not_run not run$([ "$session_only" -eq 0 ] || echo ", $session_only session only")"
  [ $((escaped + session_only + fail + not_run)) -eq 0 ]
}
