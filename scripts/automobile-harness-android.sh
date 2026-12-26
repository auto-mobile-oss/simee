#!/usr/bin/env bash
# Drives a simee device with AutoMobile through a private daemon (scripts/automobile-daemon.sh):
# its own one, or the shared one AM_DAEMON_ENV names (scripts/automobile-farm.sh). Prints a
# pass/fail line and the wall time per tool and writes the matrix to <logs>/coverage.tsv.
#
#   scripts/automobile-harness-android.sh emulator-5554 [auto-mobile checkout]   # attach to a running simee
#   scripts/automobile-harness-android.sh @<avd> [auto-mobile checkout]          # AutoMobile boots it (via `make shim`)
#
# --gate runs it under the no-adb/no-simctl gate (scripts/automobile-gate.sh) and fails on any escaped
# call. --gate-record runs it under the same gate with the real tools behind the shims: every call is
# logged against the AutoMobile tool that made it, nothing that made one passes, and it fails the same way.
# The checkout is the argument, else $AUTO_MOBILE_DIR, else ../auto-mobile, and runs from source (bun src/index.ts).
# HARNESS_ONLY=<regex> limits the run to matching tool lines (the method steps' lines start with
# `simee:<methods>`, so HARNESS_ONLY='^simee:' runs only them).
#
# Method steps (#3466, scripts/automobile-method-steps.sh): after the tool list, one step per simee
# method AutoMobile should call instead of adb (key, ime, settings, launch extras, app ops, users,
# content, screen_lock, observe on the stock path), each called through simee itself and read back
# from the device. Each passes only when every call succeeds, every read-back matches, simee's call
# trace (SIMEE_CALL_TRACE, <logs>/simee-calls.jsonl) shows the method ran and the gate log gained
# nothing. They count toward the exit status only under --gate; without it they are reported as
# `(not gated)`. A daemon joined through AM_DAEMON_ENV, or a
# `simee serve` already running, has its own environment: set SIMEE_CALL_TRACE there.
#
# Fixture apps (ondevice/android, docs/development.md "On-device projects"): an attached device
# gets the APKs `scripts/ondevice-build.sh android` wrote to $SIMEE_FIXTURES_DIR (default
# ondevice/out/android) whose names match HARNESS_FIXTURES (an extended regex, default
# `^playground-app-`; `.` installs every one). No APKs there is a note, never a failure; an install
# that fails is a note too, since a fixture can need a form factor this device isn't (wear, tv).
#
# HARNESS_FORM_FACTOR=phone|tablet|foldable|tv|watch|auto fits the steps to an attached device of that
# kind (scripts/ci/x86-harness.sh sets it): taps land on its screen, the steps that open Settings open
# the app that is Settings there (a TV, a watch and a car have no com.android.settings), as its current
# user (a car's is 10), and a foldable is also folded and unfolded. Unset, every device gets a phone's.
# HARNESS_FAIL_SHOT=<serial> saves a screenshot and what the guest says is in front beside each failed tool's log.
#
# The audio tools (captureAudio, injectAudioInput) need emu's gRPC service, which is off unless
# asked for: a device AutoMobile boots here gets SIMEE_EMU_GRPC=1; a running one must have been
# started with `-grpc <port>` or SIMEE_EMU_GRPC=1 (its running-instance file then has grpc.port).
set -euo pipefail
# --gate: run the whole harness under the no-adb/no-simctl gate (scripts/automobile-gate.sh, #3346)
# and fail if any call escaped to adb, simctl, devicectl or xctrace. Off by default until #2489 passes.
if [ "${1:-}" = --gate ] || [ "${1:-}" = --gate-record ]; then
  record=()
  [ "$1" = --gate ] || record=(--record)
  shift
  gate=$(cd "$(dirname "$0")" && pwd)/automobile-gate.sh
  # install_fixtures runs the real adb (the one stock-tool step); the shim must not stand in for it.
  ADB=${ADB:-$(command -v adb || true)}
  if [ -n "$ADB" ]; then export ADB; else unset ADB; fi
  export SIMEE_GATE_LOG=${SIMEE_GATE_LOG:-$(mktemp "${TMPDIR:-/tmp}/simee-gate.XXXXXX")}
  rc=0
  "$gate" run ${record[@]+"${record[@]}"} -- "$0" "$@" || rc=$?
  "$gate" report "$SIMEE_GATE_LOG" || rc=$?
  exit "$rc"
fi
target=${1:?usage: scripts/automobile-harness-android.sh <emulator-PORT|@avd> [auto-mobile checkout]}
repo=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=am-checkout.sh
. "$repo/scripts/am-checkout.sh"
am_dir=$(am_checkout "${2:-}")

if [[ "$target" == @* ]]; then
  # Let AutoMobile launch the AVD itself; the SDK overlay makes its "emulator" simee, which
  # inherits SIMEE_EMU_GRPC through AutoMobile's daemon.
  shim="${SIMEE_SDK:-$HOME/.simee/sdk}"
  # Under the gate ANDROID_HOME is the gate's overlay: build simee's from the real SDK, then put the
  # gate's adb in front of that one too.
  [ -x "$shim/emulator/emulator" ] ||
    ANDROID_HOME=${SIMEE_GATE_REAL_SDK:-${ANDROID_HOME:-}} ANDROID_SDK_ROOT=${SIMEE_GATE_REAL_SDK:-${ANDROID_SDK_ROOT:-}} \
      "$repo/scripts/sdk-shim.sh" "$shim"
  if [ -n "${SIMEE_GATE_LOG:-}" ]; then
    "$repo/scripts/automobile-gate.sh" sdk "$shim" "${SIMEE_GATE_STEP_FILE%/*}/avd-sdk"
    shim="${SIMEE_GATE_STEP_FILE%/*}/avd-sdk"
  fi
  export ANDROID_HOME="$shim" ANDROID_SDK_ROOT="$shim"
  export SIMEE_EMU_GRPC="${SIMEE_EMU_GRPC:-1}"
  acquire=(getAndroid --avd-name "${target#@}")
else
  acquire=(getAndroid --device-id "$target")
  # A running device: say up front when its gRPC service is off, so the audio tools' failures
  # aren't a mystery.
  port=${target#emulator-}
  running="$HOME/Library/Caches/TemporaryItems/avd/running"
  if ! grep -lsx "port.serial=$port" "$running"/pid_*.ini 2>/dev/null | xargs grep -qs '^grpc.port='; then
    echo "note: $target advertises no gRPC service; captureAudio and injectAudioInput need emu started with -grpc <port> or SIMEE_EMU_GRPC=1" >&2
  fi
fi

# The real adb, for what the harness itself does to an attached device before AutoMobile has it.
harness_adb() {
  if [ -n "${ADB:-}" ]; then echo "$ADB"; else
    command -v adb || echo "${ANDROID_HOME:-$HOME/Library/Android/sdk}/platform-tools/adb"
  fi
}

# Installs the built fixture APKs on an attached device, through adb: the one stock-tool step here,
# for a device AutoMobile hasn't acquired yet (an @avd target has no serial until it boots).
install_fixtures() {
  local serial=$1 dir=${SIMEE_FIXTURES_DIR:-$repo/ondevice/out/android} want=${HARNESS_FIXTURES:-^playground-app-}
  local adb apk n=0
  adb=$(harness_adb)
  [ -x "$adb" ] || {
    echo "note: no adb: fixtures not installed" >&2
    return 0
  }
  for apk in "$dir"/*.apk; do
    [ -e "$apk" ] || continue
    [[ "$(basename "$apk")" =~ $want ]] || continue
    n=$((n + 1))
    if "$adb" -s "$serial" install -r -t "$apk" >/dev/null 2>&1; then
      echo "fixture: installed $(basename "$apk")"
    else
      echo "note: $(basename "$apk") did not install on $serial" >&2
    fi
  done
  [ "$n" -gt 0 ] || echo "note: no fixture APKs matching $want in $dir (scripts/ondevice-build.sh android)" >&2
}
[[ "$target" == @* ]] || install_fixtures "$target"

# What the steps need to know about the device: a phone's answers, unless HARNESS_FORM_FACTOR says to ask.
tap_x=540 tap_y=1200
settings_app=com.android.settings settings_activity=.Settings device_user=0
if [ -n "${HARNESS_FORM_FACTOR:-}" ]; then
  [[ "$target" != @* ]] || {
    echo "HARNESS_FORM_FACTOR needs a running device (emulator-<port>), not $target" >&2
    exit 2
  }
  ask() { "$(harness_adb)" -s "$target" shell "$@" </dev/null | tr -d '\r' || true; }
  device_user=$(ask am get-current-user)
  component=$(ask cmd package resolve-activity --brief --user "$device_user" -a android.settings.SETTINGS | tail -1)
  size=$(ask wm size | sed -nE 's/^Physical size: ([0-9]+x[0-9]+)$/\1/p')
  [[ "$device_user" =~ ^[0-9]+$ && "$component" == */* && "$size" == *x* ]] || {
    echo "$target didn't say its user, Settings app and screen size: [$device_user] [$component] [$size]" >&2
    exit 1
  }
  settings_app=${component%%/*} settings_activity=${component#*/}
  # The middle of a screen the phone's point is off.
  if [ "$tap_x" -ge "${size%x*}" ] || [ "$tap_y" -ge "${size#*x}" ]; then
    tap_x=$((${size%x*} / 2)) tap_y=$((${size#*x} / 2))
  fi
  echo "form factor: $HARNESS_FORM_FACTOR, screen $size, taps at $tap_x,$tap_y, Settings $component, user $device_user"
fi

log=$(mktemp -d "${TMPDIR:-/tmp}/simee-am-run.XXXXXX")
export SIMEE_CALL_TRACE=${SIMEE_CALL_TRACE:-$log/simee-calls.jsonl}
# The trace is written by the process that runs a call: a running `simee serve` would take the calls
# (SIMEE_CALL_TRACE is not part of the forward handshake), so every call runs in its own process.
export SIMEE_IN_PROCESS=1
# shellcheck source=automobile-daemon.sh
. "$repo/scripts/automobile-daemon.sh"
# shellcheck source=automobile-tool-run.sh
. "$repo/scripts/automobile-tool-run.sh"
session=
simee_bin=${SIMEE:-$repo/target/release/simee}
[ -x "$simee_bin" ] || simee_bin=$(command -v simee || echo "$simee_bin")
# The device the method steps run on, and whether the screen_lock step's PIN may still be set.
step_device=$target
lock_open=
cleanup() {
  # shellcheck disable=SC2015
  [ -z "$lock_open" ] || method_step_clear_lock "$simee_bin" "$step_device" || true
  am_release "$session"
  am_daemon_down
  echo "logs: $log (coverage: $log/coverage.tsv)"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
gate_step "(daemon)"
am_daemon_up "$am_dir"
gate_daemon_started

echo "== ${acquire[*]}"
gate_step "${acquire[0]}"
acquired=1
out=$(am "${acquire[@]}" 2>&1) || acquired=
echo "$out" | tail -"$([ -n "$acquired" ] && echo 15 || echo 30)"
if [ -n "$acquired" ]; then
  if [[ "$target" == @* ]]; then
    step_device=$(echo "$out" | grep -oE 'emulator-[0-9]+' | head -1 || true)
    step_device=${step_device:-${target#@}}
  fi
  session=$(echo "$out" | grep -oE 'sessionUuid[^0-9a-f]*[0-9a-f-]{36}' | head -1 | grep -oE '[0-9a-f-]{36}' || true)
fi
# Without a session every tool is reported as `not run`, never left out.
[ -n "$session" ] || echo "acquire failed: no session, so no tool can run" >&2
[ -z "$session" ] || gate_idle "${GATE_IDLE_S:-20}"
gate_step ""

# One line per tool: name, then arguments. Extend as simee grows; the matrix shows what's left.
tools=(
  "observe"
  "listDevices"
  "pressButton --button home"
  "swipeOn --direction up"
  "pressButton --button home"
  # AutoMobile refuses a coordinate tap on a stale frame context: observe the home screen first
  # (am_run_tools tries once more when the launcher changed since).
  "observe"
  "tapAt --x $tap_x --y $tap_y"
  "launchApp --appId $settings_app"
  "swipeOn --direction up"
  "rotate --orientation landscape --lockOrientation true"
  "rotate --orientation portrait"
  "pressButton --button back"
  "recentApps"
  "homeScreen"
  "listApps"
  "getDeviceState"
  "setSensor --sensor light --value [123]"
  "setSensor --sensor acceleration --value [0,9.8,0]"
  "setSensor --sensor light --reset true"
  "shake --duration 500"
  "clipboard --action copy --text simee"
  "biometricAuth --action match --modality fingerprint"
  "sendSms --phoneNumber 5551234 --message hello"
  "phoneCall --action call --phoneNumber 5551234"
  "phoneCall --action cancel --phoneNumber 5551234"
  "statusBar --action get"
  "wakeAndUnlock"
  "setDeviceState --location {\"mode\":\"static\",\"latitude\":37.422,\"longitude\":-122.084}"
  "setDeviceState --networkCondition {\"profile\":\"3g\"}"
  "setDeviceState --networkCondition {\"reset\":true}"
  "displayConfig --theme dark"
  "displayConfig --theme light"
  "getLogs --since sessionStart --minPriority E"
  "systemTray --action open"
  "systemTray --action close"
  "openLink --url https://example.com"
  "pressButton --button home"
  "multiTouch --action tap --x $tap_x --y $tap_y"
  "pinchOn --direction in"
  "videoRecording --action start"
  # Something to record: a stop right after the start can come before the encoder's first
  # frame, which on an emulated CPU takes over half a second, and leaves an empty file.
  "swipeOn --direction up"
  "videoRecording --action stop"
  "captureAudio --seconds 1"
  "injectAudioInput --tone {\"frequencyHz\":440,\"durationMs\":500}"
  "deviceSnapshot --action capture --snapshotName simee-harness"
)
if [ "${HARNESS_FORM_FACTOR:-}" = foldable ]; then
  tools+=(
    "setPosture --posture closed"
    "observe"
    "setPosture --posture half_opened"
    "setPosture --posture opened"
    "observe"
  )
fi
am_coverage_start
am_run_tools "$session" "${tools[@]}"
status=0
am_coverage_end || status=1
if [ -z "$session" ] && [[ "$target" == @* ]]; then
  echo "== simee method steps: not run (AutoMobile did not boot $target)"
  exit 1
fi

# The method steps (scripts/automobile-method-steps.sh, #3466).
# shellcheck source=automobile-method-steps.sh
. "$repo/scripts/automobile-method-steps.sh"
[ "${HARNESS_FORM_FACTOR:-}" != foldable ] || method_steps+=("${foldable_method_steps[@]}")
gated=${SIMEE_GATE_LOG:-}
# Their own totals: these steps call simee directly, so they say nothing about AutoMobile's tools.
steps_pass=0
steps_fail=0
for row in "${method_steps[@]}"; do
  methods=${row%%|*}
  calls=${row#*|}
  calls=${calls//\{settings\}/$settings_app}
  calls=${calls//\{settings_activity\}/$settings_activity}
  calls=${calls//\{user\}/$device_user}
  line="simee:$methods $calls"
  if [ -n "${HARNESS_ONLY:-}" ] && ! [[ "$line" =~ $HARNESS_ONLY ]]; then continue; fi
  step_out="$log/method-$(printf '%s' "$methods" | tr -c 'A-Za-z0-9' _).out"
  : >"$step_out"
  [[ "$methods" != screen_lock* ]] || lock_open=1
  trace_before=$(method_step_lines "$SIMEE_CALL_TRACE")
  gate_before=$(method_step_lines "$gated")
  t0=$(now_ms)
  rc=0
  why=
  last=$log/method-last.out
  : >"$last"
  while [ -n "$calls" ]; do
    call=${calls%% ;; *}
    if [ "$call" = "$calls" ]; then calls=; else calls=${calls#* ;; }; fi
    if [[ "$call" == expect\ * ]]; then
      # The previous call's output must match; the first miss is the step's.
      pattern=${call#expect }
      if method_step_expect "$pattern" "$last"; then
        printf 'expect %s: ok\n' "$pattern" >>"$step_out"
      else
        printf 'expect %s: no match\n' "$pattern" >>"$step_out"
        [ -n "$why" ] || why="read back: no line matches $pattern"
      fi
      continue
    fi
    call=${call//\{device\}/$step_device}
    read -r -a argv <<<"$call"
    # Every call runs even after one fails, so a step's cleanup (delete the setting, clear the PIN)
    # still happens; the first failure is the step's.
    one_rc=0
    "$simee_bin" "${argv[@]}" >"$last" 2>&1 || one_rc=$?
    printf '$ simee %s\n%s\n' "$call" "$(cat "$last")" >>"$step_out"
    [ "$one_rc" -eq 0 ] || printf 'call failed: exit %s\n' "$one_rc" >>"$step_out"
    [ "$rc" -ne 0 ] || rc=$one_rc
  done
  verdict=$(method_step_verdict "$methods" "$rc" "$step_out" "$SIMEE_CALL_TRACE" "$trace_before" "$gated" "$gate_before" "$([[ "$step_device" == emulator-* ]] && echo "$step_device")")
  [ -z "$why" ] || [ "$verdict" != pass ] || verdict="fail: $why"
  if [[ "$methods" == screen_lock* ]]; then
    # The step's own second call should have cleared the PIN; if the step isn't clean, clear it here.
    [ "$verdict" = pass ] || method_step_clear_lock "$simee_bin" "$step_device"
    lock_open=
  fi
  ms=$(($(now_ms) - t0))
  case $verdict in
    pass)
      result=pass
      steps_pass=$((steps_pass + 1))
      ;;
    *)
      result=fail
      steps_fail=$((steps_fail + 1))
      ;;
  esac
  printf '%-40s %s %6d ms  %s%s\n' "simee:$methods" "$result" "$ms" "${verdict#pass}" "$([ -n "$gated" ] || [ "$result" = pass ] || echo ' (not gated)')"
  printf '%s\t%s\t%s\t0\n' "simee:$methods" "$result" "$ms" >>"$log/coverage.tsv"
done
echo "== simee method steps (called directly, not through AutoMobile): $steps_pass passed, $steps_fail failed$([ -n "$gated" ] || echo ' (not gated: --gate counts them)')"
[ -z "$gated" ] || [ "$steps_fail" -eq 0 ] || status=1
[ "$status" -eq 0 ]
