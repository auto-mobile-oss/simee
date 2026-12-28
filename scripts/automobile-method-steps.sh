# shellcheck shell=bash
# The method steps of scripts/automobile-harness-android.sh (#3466): one step per simee method
# AutoMobile should call instead of adb. Each step calls the method through simee itself (the
# owner's decision on #3466: AutoMobile's own switch is milestone 21's, #2417 and #2489) and reads
# the change back from the device. Source this file.
#
# Each row is `methods|call[ ;; call...]`: the simee methods the step must reach (comma separated;
# `method@stock` also requires that path ran), then what the step runs, in order. A call is a
# `simee` command line with `{device}` for the step's serial, or `expect <regex>`, which the
# previous call's output must match (grep -E, one line). Words split on spaces, so a JSON argument
# has none. `{settings}`, `{settings_activity}` and `{user}` are the device's Settings app, its main
# activity and the current user: com.android.settings, .Settings and 0 unless the harness was told the
# form factor (HARNESS_FORM_FACTOR). A step that changes the device puts it back in the same row.
#
# A step passes when every call succeeds, every `expect` matches, the gate log
# (scripts/automobile-gate.sh) gained no line while it ran, and simee's call trace
# (SIMEE_CALL_TRACE, crates/sim-api/src/call_trace.rs) gained an `ok` line for each method named.

# shellcheck disable=SC2034 # read by the harness that sources this
method_steps=(
  # stock: uiautomator over adb, so the frame names it as its source.
  'observe@stock|observe {device} --backend stock ;; expect "source":"uiautomator"'
  'key|key {device} KEYCODE_VOLUME_DOWN --long-press ;; expect "long_press": true'
  # current, then list marks that same IME as the default with `*`.
  'ime|ime {device} current ;; expect ^[A-Za-z0-9_.]+/[A-Za-z0-9_.$]+$ ;; ime {device} list ;; expect ^\* '
  'launch,foreground|launch {device} {settings} --activity {settings_activity} --extras {"simee_harness":"1"} --flag FLAG_ACTIVITY_NEW_TASK --wait-foreground ;; foreground {device} ;; expect ^bundle_id: {settings}$'
  'settings|settings {device} put system simee_harness 1 ;; settings {device} get system simee_harness ;; expect ^1$ ;; settings {device} delete system simee_harness ;; settings {device} get system simee_harness ;; expect ^null$'
  # Set, read back, then back to `default`, the mode a fresh image has. An op any app has: Android puts
  # SCHEDULE_EXACT_ALARM back to `default` for an app that never asked for that permission, as Settings on API 34.
  'app_ops,notification_policy|app-ops {device} {settings} --op VIBRATE --mode ignore ;; expect "mode": "ignore" ;; app-ops {device} {settings} --op VIBRATE --mode default ;; expect "mode": "default" ;; notification-policy {device} ;; expect "dnd_access"'
  # `users` lists (it creates none), and launch runs as the user it names.
  'users,launch|users {device} ;; expect "current": {user} ;; launch {device} {settings} --user {user} ;; expect ^[0-9]+$'
  # A row every image has. font_scale isn't one: API 34 has none until the text size is set.
  'content|content {device} query content://settings/system --projection name ;; expect ^name=screen_brightness_mode$'
  # A throwaway PIN, set and cleared in one step, so the device is left with no lock.
  'screen_lock,foreground|screen-lock {device} --pin 7391 ;; foreground {device} ;; expect ^secure: true$ ;; screen-lock {device} --none --old 7391 ;; foreground {device} ;; expect ^secure: false$'
)

# Only on a foldable (HARNESS_FORM_FACTOR=foldable). The guest's own answers, not simee's: the device state
# the window manager committed, and the size the display is laid out at (docs/form-factors.md "Foldables").
# shellcheck disable=SC2034 # read by the harness that sources this
foldable_method_steps=(
  "fold,exec|fold {device} closed ;; exec {device} /system/bin/dumpsys device_state ;; expect CommittedState=.*CLOSED ;; exec {device} /system/bin/wm size ;; expect 1080x2092$ ;; fold {device} half-opened ;; exec {device} /system/bin/dumpsys device_state ;; expect CommittedState=.*HALF_OPENED ;; fold {device} opened ;; exec {device} /system/bin/dumpsys device_state ;; expect CommittedState=.*[^_]OPENED"
  # The hinge sensor alone, which is what the guest folds by.
  'sensor,exec|call sensor {"device":"{device}","name":"hinge-angle0","values":[0]} ;; exec {device} /system/bin/sleep 2 ;; exec {device} /system/bin/dumpsys device_state ;; expect CommittedState=.*CLOSED ;; call sensor {"device":"{device}","name":"hinge-angle0","values":[90]} ;; exec {device} /system/bin/sleep 2 ;; exec {device} /system/bin/dumpsys device_state ;; expect CommittedState=.*HALF_OPENED ;; call sensor {"device":"{device}","name":"hinge-angle0","values":[180]} ;; exec {device} /system/bin/sleep 2 ;; exec {device} /system/bin/dumpsys device_state ;; expect CommittedState=.*[^_]OPENED'
)

# Whether the previous call's output matches an `expect` line's regex.
#   method_step_expect <regex> <output file>
method_step_expect() {
  grep -qE -- "$1" "$2"
}

# Lines in a file, 0 when it doesn't exist.
method_step_lines() {
  if [ -f "$1" ]; then wc -l <"$1" | tr -d ' '; else echo 0; fi
}

# The verdict on one step, one line: `pass` or `fail: <why>`.
#   method_step_verdict <methods> <rc> <output file> <trace file> <trace lines before> <gate log> <gate lines before> [device]
# rc is the first failing call's exit status (0 when all passed); the output file holds every
# call's output. No gate log (an empty name) skips the escape check; no trace file means nothing
# reached simee. A trace line counts only when its `device` is the target's serial, `booted` or
# empty (a call that names none); one naming another device (a farm sharing a
# trace file) doesn't. No device skips that check.
method_step_verdict() {
  local methods=$1 rc=$2 out=$3 trace=$4 trace_before=$5 gate=$6 gate_before=$7 device=${8:-}
  if [ "$rc" -ne 0 ]; then
    echo "fail: a simee call failed (exit $rc)"
    return 0
  fi
  # Only the step's own calls count: AutoMobile's daemon (`--daemon-mode`) polls simctl and devicectl
  # in the background whatever step is running, and the gate's report lists those for the run.
  local escaped=""
  if [ -n "$gate" ] && [ "$(method_step_lines "$gate")" -gt "$gate_before" ]; then
    escaped=$(tail -n +"$((gate_before + 1))" "$gate" | grep -v -- '--daemon-mode' | sed -nE 's/.*"tool":"([a-z]+)".*/\1/p' | sort -u | paste -sd, -)
  fi
  if [ -n "$escaped" ]; then
    echo "fail: escaped to $escaped"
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
        print(f"fail: the trace has no ok {method} call")
        sys.exit(0)
    if path and not any(c.get("backend_used") == path for c in ran):
        used = ",".join(sorted({c.get("backend_used", "?") for c in ran}))
        print(f"fail: simee's {method} ran on {used}, not {path}")
        sys.exit(0)
print("pass")
PY
}

# The PIN the screen_lock step sets, and what puts the device back if the step's own clear didn't.
method_step_pin=7391

# Clear the throwaway PIN with simee itself: `simee screen-lock <device> --none --old <pin>`.
# Idempotent, so it's safe after a step that already cleared it. method_step_clear_lock <simee> <device>
method_step_clear_lock() {
  "$1" screen-lock "$2" --none --old "$method_step_pin" >/dev/null 2>&1 || true
}
