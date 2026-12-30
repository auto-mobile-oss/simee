#!/usr/bin/env bash
# Boots container-boot.sh's AVD with each software Vulkan driver, twice in turns, and fails unless Android draws with
# the one asked for. Prints how they compare: a shared runner's numbers, to choose by and not to publish.
# Usage: container-gpu.sh OUT, with that script's ANDROID_HOME and ANDROID_AVD_HOME.
set -euo pipefail
out=${1:?usage: container-gpu.sh OUT} emu=target/release/emu port=5560 s=emulator-5560 pid=''
ash() { timeout 30 adb -s "$s" shell "$@" 2>&1 | tr -d '\r'; }
finish() { [ -z "$pid" ] || kill -INT "$pid" 2>/dev/null || true; }
trap finish EXIT

# Without leave to download, it names the driver's download and stops.
if "$emu" -avd box -backend container -gpu lavapipe -port "$port" >"$out/refused-gpu.txt" 2>&1; then
  echo "::error::emu started without its driver" && exit 1
fi
grep -q 'android-lavapipe-' "$out/refused-gpu.txt" || { cat "$out/refused-gpu.txt" && echo "::error::no word of the driver" && exit 1; }

for round in 1 2; do
  for mode in swiftshader lavapipe; do
    want=SwiftShader
    [ "$mode" = swiftshader ] || want=llvmpipe
    log=$out/gpu-$mode-$round.txt
    "$emu" -avd box -backend container -container-pull -wipe-data -gpu "$mode" -port "$port" >"$log" 2>&1 &
    pid=$!
    for _ in $(seq 240); do
      grep -q 'boot completed' "$log" && break
      kill -0 "$pid" 2>/dev/null || break
      sleep 0.5
    done
    grep -q 'boot completed' "$log" || { tail -20 "$log" && echo "::error::no boot with $mode" && exit 1; }
    sleep 10 # what starts after the boot
    ash dumpsys SurfaceFlinger >"$out/sf.txt" || true
    gles=$(grep -m1 '^GLES:' "$out/sf.txt" || true)
    [[ $gles == *"$want"* ]] || { echo "$gles" && echo "::error::Android doesn't draw with $want" && exit 1; }
    ash am start -W -a android.settings.SETTINGS >/dev/null
    sleep 2
    ash dumpsys gfxinfo com.android.settings reset >/dev/null
    for _ in 1 2 3 4 5; do
      ash input swipe 360 1000 360 300 300
      ash input swipe 360 300 360 1000 300
    done
    frames=$(ash dumpsys gfxinfo com.android.settings | grep -E '^(Total frames|Janky frames:|(50|90|99)th percentile)' | sed 's/^[^:]*: //' | tr '\n' ' ')
    # What it is made of is in the logs: by kind, and by mapping where the shell may read that.
    ash dumpsys meminfo surfaceflinger >"$out/memory-$mode-$round.txt" || true
    ash su 0 cat "/proc/$(ash pidof surfaceflinger)/smaps" >"$out/smaps-$mode-$round.txt" || true
    memory=$(awk '/TOTAL PSS:/ { print $3; exit }' "$out/memory-$mode-$round.txt")
    echo "$mode $round: $(sed -n 's/.*boot completed in \([0-9.]*s\).*/\1/p' "$log") to boot; frames, janky, p50, p90, p99: $frames; surfaceflinger ${memory:-?} KB" | tee -a "$out/gpu.txt"
    timeout 10 adb -s "$s" emu kill >/dev/null
    wait "$pid"
    pid=''
  done
done
