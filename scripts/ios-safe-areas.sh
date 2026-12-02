#!/usr/bin/env bash
# Measures what iOS reports about a device type's display (#1511): the safe-area insets of a
# full-screen app and UIScreen's _exclusionArea, portrait and turned with simee's own `rotate`
# (landscape-left and landscape-right), the sources of sim_core::ios_display's TABLE.
#
#   scripts/ios-safe-areas.sh DEVICE_TYPE RUNTIME [SET_DIR]
#   scripts/ios-safe-areas.sh iPhone-17 iOS-26-5
#
# Creates a throwaway simulator named `safe-area-<type>` (prefix: $SAFE_AREA_NAME_PREFIX) in a
# private device set (default: target/ios-safe-area/set, so no Simulator.app window), boots it,
# installs and runs the probe (shims/ios-safe-area, built here with the installed Xcode, or
# $SAFE_AREA_APP when it names one already built; nothing is downloaded), turns it, prints one JSON
# line per orientation, then shuts down and deletes the simulator it created, and only it. It exits
# nonzero when any orientation has no reading (scripts/test-ios-safe-areas.sh).
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
root=$(cd -- "$here/.." && pwd)
type=${1:?device type, e.g. iPhone-17}
runtime=${2:?runtime, e.g. iOS-26-5}
set_dir=${3:-$root/target/ios-safe-area/set}
mkdir -p -- "$set_dir"
# shellcheck source=xcode-env.sh
. "$here/xcode-env.sh"
simee=${SIMEE:-$root/target/debug/simee}
[ -x "$simee" ] || cargo build -q -p simee --manifest-path "$root/Cargo.toml"
app=${SAFE_AREA_APP:-$("$root/shims/ios-safe-area/build.sh" | tail -n 1)}
bundle=dev.simee.safeareaprobe
s() { "$simee" "$@" --set "$set_dir"; }

udid=$(s create "${SAFE_AREA_NAME_PREFIX:-safe-area-}$type" \
  "com.apple.CoreSimulator.SimDeviceType.$type" "com.apple.CoreSimulator.SimRuntime.$runtime" |
  tail -n 1)
echo "created $udid ($type, $runtime)" >&2
cleanup() {
  s shutdown "$udid" >/dev/null 2>&1 || true
  s delete "$udid" >/dev/null 2>&1 || true
  echo "deleted $udid" >&2
}
trap cleanup EXIT

s boot "$udid" >/dev/null
s install "$udid" "$app" >/dev/null
s launch "$udid" "$bundle" >/dev/null
container=$(xcrun simctl --set "$set_dir" get_app_container "$udid" "$bundle" data)
log=$container/Documents/safe-area.jsonl

# The last line the probe wrote once it reports `want`, waiting up to 20 s.
reading() {
  local want=$1 line
  for _ in $(seq 1 40); do
    line=$(grep -F "\"orientation\":\"$want\"" "$log" 2>/dev/null | tail -n 1 || true)
    if [ -n "$line" ]; then
      # Let the turn's animation finish, then read the settled value.
      sleep 1.5
      grep -F "\"orientation\":\"$want\"" "$log" | tail -n 1
      return
    fi
    sleep 0.5
  done
  echo "{\"orientation\":\"$want\",\"error\":\"no reading\"}"
  return 1
}

missing=()
for o in portrait landscape-left landscape-right portrait; do
  s rotate "$udid" --orientation "$o" >/dev/null
  line=$(reading "$o") || missing+=("$o")
  printf '{"type":"%s","runtime":"%s","reading":%s}\n' "$type" "$runtime" "$line"
done
if [ "${#missing[@]}" -gt 0 ]; then
  echo "ios-safe-areas: no reading for $type ($runtime) in: ${missing[*]}" >&2
  exit 1
fi
