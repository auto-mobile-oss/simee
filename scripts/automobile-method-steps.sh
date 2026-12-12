# shellcheck shell=bash
# The method steps of scripts/automobile-harness-android.sh (#3466): one step per simee method
# AutoMobile should call instead of adb. Source this file.
#
# Each row is `methods|tool line[ ;; tool line...]`: the simee methods the step must reach (comma
# separated; `method@stock` also requires that path ran), then the AutoMobile tool calls that make
# up the step. `{user}` in a later line is the user id an earlier line's output gave (`userId`).
# The tool names and arguments are what AutoMobile is asked to provide; it owns them, so change a
# row here when its tool lands under another name.
#
# A step passes when every tool call succeeds, the gate log (scripts/automobile-gate.sh) gained no
# line while it ran, and simee's call trace (SIMEE_CALL_TRACE, crates/sim-api/src/call_trace.rs)
# gained an `ok` line for each method named. AutoMobile's own adb client speaks the adb server's
# protocol and never runs the binary, so the gate alone can't see it: the trace is what shows
# that simee ran the step. A tool AutoMobile doesn't have yet is `missing`.

# shellcheck disable=SC2034 # read by the harness that sources this
method_steps=(
  "observe@stock|observe --backend stock"
  "key|pressKey --keycode KEYCODE_VOLUME_DOWN --longPress true"
  "ime|keyboard --action listImes"
  "launch|launchApp --appId com.android.settings --intent {\"component\":\"com.android.settings/.Settings\",\"extras\":[{\"key\":\"simee_harness\",\"type\":\"string\",\"value\":\"1\"}],\"flags\":[\"newTask\"]}"
  "settings|settings --action put --namespace system --key simee_harness --value 1 ;; settings --action get --namespace system --key simee_harness ;; settings --action delete --namespace system --key simee_harness"
  "app_ops,notification_policy|appOps --action get --appId com.android.settings --op SCHEDULE_EXACT_ALARM ;; notificationPolicy --action get"
  "users,launch|users --action create --name simee-harness ;; launchApp --appId com.android.settings --userId {user} ;; users --action remove --userId {user}"
  "content|content --action query --uri content://settings/system --projection name"
  # A throwaway PIN, set and cleared in one step, so the device is left with no lock.
  "screen_lock|setDeviceState --screenLock {\"type\":\"pin\",\"credential\":\"7391\"} ;; setDeviceState --screenLock {\"type\":\"none\",\"currentCredential\":\"7391\"}"
)

# Lines in a file, 0 when it doesn't exist.
method_step_lines() {
  if [ -f "$1" ]; then wc -l <"$1" | tr -d ' '; else echo 0; fi
}

# The verdict on one step, one line: `pass`, `missing: <why>` or `fail: <why>`.
#   method_step_verdict <methods> <rc> <output file> <trace file> <trace lines before> <gate log> <gate lines before> [device]
# rc is the first failing tool call's exit status (0 when all passed); the output file holds every
# call's output. No gate log (an empty name) skips the escape check; no trace file means nothing
# reached simee. A trace line counts only when its `device` is the target's serial, `booted` or
# empty (what AutoMobile sends when it names none); one naming another device (a farm sharing a
# trace file) doesn't. No device skips that check.
method_step_verdict() {
  local methods=$1 rc=$2 out=$3 trace=$4 trace_before=$5 gate=$6 gate_before=$7 device=${8:-}
  if grep -qE 'Unknown tool' "$out"; then
    echo "missing: AutoMobile has no tool for this step ($(grep -oE 'Unknown tool:? "?[A-Za-z0-9_]+' "$out" | head -1 | sed -E 's/Unknown tool:? "?//'))"
    return 0
  fi
  if [ "$rc" -ne 0 ]; then
    echo "fail: the AutoMobile tool call failed (exit $rc)"
    return 0
  fi
  if [ -n "$gate" ] && [ "$(method_step_lines "$gate")" -gt "$gate_before" ]; then
    echo "fail: escaped to $(tail -n +"$((gate_before + 1))" "$gate" | sed -nE 's/.*"tool":"([a-z]+)".*/\1/p' | sort -u | paste -sd, -)"
    return 0
  fi
  python3 -I - "$methods" "$trace" "$trace_before" "$device" <<'PY'
import json, sys

methods, trace, before, device = sys.argv[1].split(","), sys.argv[2], int(sys.argv[3]), sys.argv[4]
calls = []
try:
    with open(trace) as f:
        for n, line in enumerate(f):
            if n < before or not line.strip():
                continue
            try:
                c = json.loads(line)
                if not device or c.get("device") in (None, "", "booted", device):
                    calls.append(c)
            except ValueError:
                pass
except FileNotFoundError:
    pass
for want in methods:
    method, _, path = want.partition("@")
    ran = [c for c in calls if c.get("method") == method and c.get("ok")]
    if not ran:
        print(f"fail: AutoMobile didn't call simee's {method}")
        sys.exit(0)
    if path and not any(c.get("backend_used") == path for c in ran):
        used = ",".join(sorted({c.get("backend_used", "?") for c in ran}))
        print(f"fail: simee's {method} ran on {used}, not {path}")
        sys.exit(0)
print("pass")
PY
}

# The user id in a tool call's output (`"userId": 10` or `userId=10`), for `{user}`.
method_step_user() {
  grep -oE '"?userId"?[[:space:]]*[:=][[:space:]]*[0-9]+' "$1" | head -1 | grep -oE '[0-9]+$'
}

# The PIN the screen_lock step sets, and what puts the device back if the step's own clear didn't.
method_step_pin=7391

# Clear the throwaway PIN with simee itself: `simee screen-lock <device> --none --old <pin>`.
# Idempotent, so it's safe after a step that already cleared it. method_step_clear_lock <simee> <device>
method_step_clear_lock() {
  "$1" screen-lock "$2" --none --old "$method_step_pin" >/dev/null 2>&1 || true
}
