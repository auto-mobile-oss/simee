#!/usr/bin/env bash
# Drives a simee-booted device with AutoMobile through a private daemon
# (scripts/automobile-daemon.sh): its own one, or the shared one AM_DAEMON_ENV names
# (scripts/automobile-farm.sh), so no other AutoMobile daemon on the machine is touched.
#
# Usage: scripts/automobile-harness.sh [--gate] <udid> [auto-mobile checkout]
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
