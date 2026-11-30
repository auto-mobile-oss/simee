#!/usr/bin/env bash
# The feed transport bench of docs/research/camera-feed-v2.md: builds the sender (macOS) and the
# receiver (iOS simulator), then runs each transport at 720p and 1080p, 30 fps, 310 frames (10
# warm-up), against the booted simulator UDID. One line per run: sender and receiver CPU per
# frame, receiver latency p50 and p95. It doesn't wait for a quiet host: record the load it prints.
#
#   docs/research/camera-feed-v2/run.sh <udid> [rounds]
set -euo pipefail
udid=${1:?usage: run.sh <udid> [rounds]}
rounds=${2:-3}
here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
out=$(mktemp -d)
trap 'rm -rf -- "$out"' EXIT
xcrun --sdk iphonesimulator clang -target arm64-apple-ios17.0-simulator -fobjc-arc -O2 \
  -framework Foundation -framework CoreVideo -framework IOSurface "$here/bench_rx.m" -o "$out/bench_rx"
codesign -f -s - "$out/bench_rx" 2>/dev/null
xcrun clang -fobjc-arc -O2 -framework Foundation -framework IOSurface "$here/bench_tx.m" -o "$out/bench_tx"
sock=/tmp/simee-feed-bench-$$.sock
for round in $(seq 1 "$rounds"); do
  echo "== round $round $(date -u +%FT%TZ) load $(sysctl -n vm.loadavg)"
  for size in "1280 720" "1920 1080"; do
    read -r w h <<<"$size"
    for mode in sock sockbuf mach machzero; do
      rxmode=$mode
      [ "$mode" = machzero ] && rxmode=mach
      "$out/bench_tx" "$udid" "$sock" "$mode" "$w" "$h" 30 310 >"$out/tx.out" 2>&1 &
      tx=$!
      until grep -q ready "$out/tx.out" 2>/dev/null; do sleep 0.1; done
      rx=$(xcrun simctl spawn "$udid" "$out/bench_rx" "$sock" "$rxmode" 310 2>&1)
      wait "$tx"
      echo "$w $h $(grep '^tx' "$out/tx.out") | $rx"
    done
  done
done
