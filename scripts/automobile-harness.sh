#!/usr/bin/env bash
# Drives a simee-booted device with AutoMobile through a private daemon
# (scripts/automobile-daemon.sh): its own one, or the shared one AM_DAEMON_ENV names
# (scripts/automobile-farm.sh), so no other AutoMobile daemon on the machine is touched.
#
# Usage: scripts/automobile-harness.sh [--gate] [--gestures] <udid> [auto-mobile checkout]
# The checkout is the argument, else $AUTO_MOBILE_DIR, else ../auto-mobile. It runs from source (bun src/index.ts), so a stale dist/
# build never matters.
set -euo pipefail
# --gate: run the whole harness under the no-adb/no-simctl gate (scripts/automobile-gate.sh, #3346)
# and fail if any call escaped to adb, simctl, devicectl or xctrace. Off by default until #2489 passes.
if [ "${1:-}" = --gate ]; then
  shift
  gate=$(cd "$(dirname "$0")" && pwd)/automobile-gate.sh
  export SIMEE_GATE_LOG=${SIMEE_GATE_LOG:-$(mktemp "${TMPDIR:-/tmp}/simee-gate.XXXXXX")}
  rc=0
  "$gate" run -- "$0" "$@" || rc=$?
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
session=
cleanup() {
  am_release "$session"
  am_daemon_down
}
trap cleanup EXIT
am_daemon_up "$am_dir"

echo "== getApple"
out=$(am getApple --udid "$udid")
echo "$out" | tail -20
session=$(echo "$out" | grep -oE 'sessionUuid[^0-9a-f]*[0-9a-f-]{36}' | head -1 | grep -oE '[0-9a-f-]{36}' || true)
[ -n "$session" ] || {
  echo "no session minted" >&2
  exit 1
}
echo "== observe (session $session)"
am --session-uuid "$session" observe | tail -40
echo "== pressButton home"
am --session-uuid "$session" pressButton --button home | tail -5
[ "$gestures" = 1 ] || exit 0
# One AutoMobile call, its wall time in ms on the "== name" line's end; a failed call fails the run.
gesture() {
  local name=$1 t0 t1 out
  shift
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
