#!/usr/bin/env bash
# How soon a surface is free on the host after a simulator process lets go of it (#3279): builds
# release.m for both sides and sends 610 surfaces at 30 fps through a ring of 8 to a receiver that
# keeps the newest 1, 3 and 7. One line per run. It doesn't wait for a quiet host: record the load
# it prints. SIMEE_IOS_DEVICE_SET names the device set the simulator is in, if not the default.
#
#   docs/research/camera-feed-v2/release.sh <udid> [rounds]
set -euo pipefail
udid=${1:?usage: release.sh <udid> [rounds]}
rounds=${2:-3}
set_dir=${SIMEE_IOS_DEVICE_SET:-}
simctl=(xcrun simctl)
[ -z "$set_dir" ] || simctl+=(--set "$set_dir")
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
out=$(mktemp -d)
trap 'rm -rf -- "$out"' EXIT
xcrun --sdk iphonesimulator clang -target arm64-apple-ios17.0-simulator -fobjc-arc -O2 \
  -framework Foundation -framework CoreVideo -framework IOSurface "$here/release.m" -o "$out/release_rx"
codesign -f -s - "$out/release_rx" 2>/dev/null
xcrun clang -fobjc-arc -O2 -framework Foundation -framework IOSurface "$here/release.m" -o "$out/release_tx"
sock=/tmp/simee-feed-release-$$.sock
for round in $(seq 1 "$rounds"); do
  for keep in 1 3 7; do
    "$out/release_tx" "$udid" "${set_dir:--}" "$sock" 610 30 8 >"$out/tx.out" 2>&1 &
    tx=$!
    until grep -q ready "$out/tx.out" 2>/dev/null; do sleep 0.1; done
    "${simctl[@]}" spawn "$udid" "$out/release_rx" "$sock" 610 "$keep"
    wait "$tx"
    echo "round $round keep=$keep load $(sysctl -n vm.loadavg) $(grep '^release_ms' "$out/tx.out")"
  done
done
