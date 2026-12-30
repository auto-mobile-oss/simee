#!/usr/bin/env bash
# Repository checks that need an iPhone simulator, on a Mac with Xcode, an iOS runtime and the Metal Toolchain:
#
#   scripts/ci/ios-device-checks.sh <simee> <output dir>
#
# Builds the prototype viewer, makes a simulator, runs scripts/plan-screens-check.sh on it (#5476) and
# deletes the simulator.
set -euo pipefail
usage="usage: ios-device-checks.sh <simee> <output dir>"
simee=$(realpath "${1:?$usage}") out=${2:?$usage}
here=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$out"
# shellcheck source=scripts/xcode-env.sh
. "$here/xcode-env.sh"

"$here/ondevice-build.sh" ios:prototype-viewer
udid=$(xcrun simctl create simee-device-checks "iPhone 17")
trap 'xcrun simctl shutdown "$udid" >/dev/null 2>&1 || true; xcrun simctl delete "$udid" || true' EXIT
xcrun simctl boot "$udid"
xcrun simctl bootstatus "$udid" >"$out/boot.txt"
RUNS=${RUNS:-10} "$here/plan-screens-check.sh" "$simee" "$udid" ios "$here/../ondevice/out/ios/prototype-viewer/PrototypeViewer.app" 2>&1 |
  tee "$out/plan-screens.txt"
