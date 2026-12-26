#!/usr/bin/env bash
# Drives a simee-booted device with AutoMobile through a private daemon
# (scripts/automobile-daemon.sh): its own one, or the shared one AM_DAEMON_ENV names
# (scripts/automobile-farm.sh), so no other AutoMobile daemon on the machine is touched. Runs its
# tool list, prints a line per tool and writes the matrix to <logs>/coverage.tsv
# (scripts/automobile-tool-run.sh says what each result means). HARNESS_ONLY=<regex> limits the run.
#
# Usage: scripts/automobile-harness.sh [--gate | --gate-record] [--gestures] <udid> [auto-mobile checkout]
# The checkout is the argument, else $AUTO_MOBILE_DIR, else ../auto-mobile. It runs from source (bun src/index.ts), so a stale dist/
# build never matters.
#
# Fixture apps (ondevice/ios/FIXTURES.md): before AutoMobile acquires the device it gets the apps
# `scripts/ondevice-build.sh ios:fixtures` wrote to $SIMEE_IOS_FIXTURES_DIR (default
# ondevice/out/ios/fixtures) whose names match HARNESS_FIXTURES (an extended regex, default `.`: every
# one), installed by simee ($SIMEE, else target/release/simee, else the one on PATH). None built, or an
# install that fails, is a note, never a failure.
set -euo pipefail
# --gate: run the whole harness under the no-adb/no-simctl gate (scripts/automobile-gate.sh, #3346)
# and fail if any call escaped to adb, simctl, devicectl or xctrace. Off by default until #2489 passes.
# --gate-record: the same with the real tools behind the shims, so every call is logged against the
# AutoMobile tool that made it; nothing that made one passes, and it fails the same way.
if [ "${1:-}" = --gate ] || [ "${1:-}" = --gate-record ]; then
  record=()
  [ "$1" = --gate ] || record=(--record)
  shift
  gate=$(cd "$(dirname "$0")" && pwd)/automobile-gate.sh
  export SIMEE_GATE_LOG=${SIMEE_GATE_LOG:-$(mktemp "${TMPDIR:-/tmp}/simee-gate.XXXXXX")}
  rc=0
  "$gate" run ${record[@]+"${record[@]}"} -- "$0" "$@" || rc=$?
  "$gate" report "$SIMEE_GATE_LOG" || rc=$?
  exit "$rc"
fi
# --gestures: also run AutoMobile's multi-touch tools (pinchOn, multiTouch, dragPath, dragAndDrop) in
# Settings, each call's wall time printed (#1176). They go through AutoMobile's own runner, not simee's
# pinch/multi_touch/drag_path/drag_and_drop methods.
gestures=0
if [ "${1:-}" = --gestures ]; then
  gestures=1
  shift
fi
udid=${1:?usage: scripts/automobile-harness.sh <udid> [auto-mobile checkout]}
repo=$(cd "$(dirname "$0")/.." && pwd)
# shellcheck source=am-checkout.sh
. "$repo/scripts/am-checkout.sh"
# shellcheck source=xcode-env.sh
. "$repo/scripts/xcode-env.sh"
am_require_xcode
am_dir=$(am_checkout "${2:-}")

# shellcheck source=automobile-daemon.sh
. "$repo/scripts/automobile-daemon.sh"
# shellcheck source=automobile-tool-run.sh
. "$repo/scripts/automobile-tool-run.sh"
# Installs the built fixture apps. In its own process, on the native path: a running `simee serve`
# isn't asked, and under --gate nothing here is a stock tool's call.
install_fixtures() {
  local dir=${SIMEE_IOS_FIXTURES_DIR:-$repo/ondevice/out/ios/fixtures} want=${HARNESS_FIXTURES:-.}
  local simee_bin=${SIMEE:-$repo/target/release/simee} app n=0
  [ -x "$simee_bin" ] || simee_bin=$(command -v simee || true)
  [ -n "$simee_bin" ] || {
    echo "note: no simee: fixtures not installed (cargo build --release -p simee)" >&2
    return 0
  }
  for app in "$dir"/*.app; do
    [ -d "$app" ] || continue
    [[ "$(basename "$app")" =~ $want ]] || continue
    n=$((n + 1))
    if SIMEE_IN_PROCESS=1 "$simee_bin" install "$udid" "$app" >/dev/null 2>&1; then
      echo "fixture: installed $(basename "$app")"
    else
      echo "note: $(basename "$app") did not install on $udid" >&2
    fi
  done
  [ "$n" -gt 0 ] || echo "note: no fixture apps matching $want in $dir (scripts/ondevice-build.sh ios:fixtures)" >&2
}
gate_step "(fixtures)"
install_fixtures

log=$(mktemp -d "${TMPDIR:-/tmp}/simee-am-run.XXXXXX")
session=
cleanup() {
  am_release "$session"
  am_daemon_down
  echo "logs: $log (coverage: $log/coverage.tsv)"
}
trap cleanup EXIT
gate_step "(daemon)"
am_daemon_up "$am_dir"
gate_daemon_started

echo "== getApple"
gate_step getApple
out=$(am getApple --udid "$udid" 2>&1) || true
echo "$out" | tail -20
session=$(echo "$out" | grep -oE 'sessionUuid[^0-9a-f]*[0-9a-f-]{36}' | head -1 | grep -oE '[0-9a-f-]{36}' || true)
# Without a session every tool is reported as `not run`, never left out.
[ -n "$session" ] || echo "acquire failed: no session, so no tool can run" >&2
[ -z "$session" ] || gate_idle "${GATE_IDLE_S:-20}"
gate_step ""

# One line per tool: name, then arguments. None needs a fixture app; the ones that do are in
# docs/automobile-tool-matrix.md.
tools=(
  "observe"
  "listDevices"
  "listDeviceImages --platform ios"
  "pressButton --button home"
  "launchApp --appId com.apple.Preferences"
  "observe"
  "hitTest --x 200 --y 300"
  "tapOn --selector {\"text\":\"General\"}"
  "launchApp --appId com.apple.Preferences --coldBoot true"
  "swipeOn --direction up"
  "swipeAt --from {\"x\":200,\"y\":300} --to {\"x\":200,\"y\":600}"
  "observe"
  "tapAt --x 50 --y 50 --coordinateSpace percent"
  "launchApp --appId com.apple.Preferences --coldBoot true"
  "pinchOn --direction out"
  "multiTouch --action tap --fingers 2 --x 50 --y 50 --coordinateSpace percent"
  "dragPath --points [{\"x\":30,\"y\":60},{\"x\":50,\"y\":50},{\"x\":70,\"y\":60}] --coordinateSpace percent --holdMs 200"
  "snapshotOf --rectangle {\"left\":16,\"top\":100,\"right\":386,\"bottom\":300}"
  "keyboard --action detect"
  "terminateApp --appId com.apple.Preferences"
  "homeScreen"
  "listApps"
  "getDeviceState"
  "getDeepLinks --appId com.apple.mobilesafari"
  "getAppPermissions --appId com.apple.mobilesafari"
  "shake"
  "clipboard --action copy --text simee"
  "clipboard --action get"
  "biometricAuth --action enroll --modality face"
  "biometricAuth --action match --modality face"
  "statusBar --action override --time 9:41 --batteryLevel 100"
  "statusBar --action clear"
  "wakeAndUnlock"
  "setDeviceState --location {\"mode\":\"static\",\"latitude\":37.422,\"longitude\":-122.084}"
  "displayConfig --theme dark"
  "displayConfig --theme light"
  "accessibility"
  "systemAlerts --action get"
  "getLogs --appId com.apple.Preferences --maxLines 20"
  "systemTray --action open"
  "systemTray --action close"
  "openLink --url https://example.com"
  # Safari turns; the Settings app does not on an iPhone.
  "rotate --orientation landscape"
  "rotate --orientation portrait"
  "pressButton --button home"
  "videoRecording --action start"
  "swipeOn --direction up"
  "videoRecording --action stop"
  "captureAudio --seconds 1"
  "deviceSnapshot --action capture --snapshotName simee-harness --includeAppData false"
  # Last: going home from the app switcher often fails, and then AutoMobile's runner stays busy for
  # about 17 s and refuses what comes next.
  "recentApps"
  "homeScreen"
)
am_coverage_start
am_run_tools "$session" "${tools[@]}"
status=0
am_coverage_end || status=1
[ -n "$session" ] || exit 1
[ "$gestures" = 1 ] || exit "$status"
# One AutoMobile call, its wall time in ms on the "== name" line's end; a failed call fails the run.
# AutoMobile reads the screen first, untimed: a gesture may have moved it, and `dragPath` then refuses
# ("Stale frame context; observe a fresh frame before retrying", #1176).
gesture() {
  local name=$1 t0 t1 out
  shift
  am --session-uuid "$session" observe >/dev/null 2>&1 || echo "note: observe before $name failed" >&2
  t0=$(python3 -c 'import time; print(time.monotonic())')
  out=$(am --session-uuid "$session" "$@") || {
    echo "$out" | tail -20
    echo "== $name: failed" >&2
    return 1
  }
  t1=$(python3 -c 'import time; print(time.monotonic())')
  echo "$out" | tail -5
  echo "== $name: $(python3 -c "print(round(($t1 - $t0) * 1000))") ms"
}
echo "== launchApp Settings"
am --session-uuid "$session" launchApp --appId com.apple.Preferences | tail -5
gesture "pinchOn out" pinchOn --direction out
gesture "pinchOn in, rotationDegrees 30" pinchOn --direction in --rotationDegrees 30
gesture "multiTouch tap, 2 fingers" multiTouch --action tap --fingers 2 --x 50 --y 50 --coordinateSpace percent
gesture "multiTouch swipe up, 2 fingers" multiTouch --action swipe --fingers 2 --direction up --x 50 --y 60 --coordinateSpace percent
gesture "dragPath, 3 points" dragPath --points '[{"x":30,"y":60},{"x":50,"y":50},{"x":70,"y":60}]' --coordinateSpace percent --holdMs 200
# The taps above can open a Settings page: start again from its root list, where both rows are.
am --session-uuid "$session" launchApp --appId com.apple.Preferences --coldBoot true | tail -5
gesture "dragAndDrop General to Accessibility" dragAndDrop --source '{"text":"General"}' --target '{"text":"Accessibility"}'
[ "$status" -eq 0 ]
