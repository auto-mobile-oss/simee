#!/usr/bin/env bash
# What a device does after its boot, for several ways to start it, in turn on one machine (#2720):
#   scripts/ci/post-boot-arms.sh <emu> <image directory> <output dir> <minutes> <offset>
set -euo pipefail
emu=$1 image=$2 out=$3 minutes=$4 offset=$5
here=$(dirname "$0")
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/post-boot-avd
mkdir -p "$ANDROID_AVD_HOME"
adb=$ANDROID_HOME/platform-tools/adb
create() { "$emu" -create-avd "$1" -sysdir "$image" -cores 4 -memory "${2:-2048}" -lcd 720x1280@320 -require-golden; }
create first >"$out/golden.log" 2>&1
"$emu" -delete-avd first
arms=(base port nolog)
end=$((SECONDS + minutes * 60))
r=0
while [ $SECONDS -lt $end ]; do
  r=$((r + 1))
  for i in "${!arms[@]}"; do
    arm=${arms[$(((i + r + offset) % ${#arms[@]}))]}
    mem=2048 log='*:I' way=stock
    [ "$arm" = port ] && way=port
    case $arm in
      nolog) log='*:S' ;;
      mem*) mem=${arm#mem} ;;
      *) ;;
    esac
    create dev "$mem" >"$out/create.log" 2>&1
    sync
    sleep 3
    f=$out/$arm-$r
    EMU_GUEST_LOG=$way setsid "$emu" -avd dev -port 5554 -no-window -no-audio -no-boot-anim -accel on -verbose -logcat "$log" -logcat-output "$RUNNER_TEMP/logcat.txt" >"$f.log" 2>&1 </dev/null &
    pid=$!
    until grep -q '^emu: boot completed' "$f.log"; do
      kill -0 $pid
      sleep 0.05
    done
    timeout 100 python3 -I "$here/post-boot-sample.py" record "$adb" emulator-5554 "$pid" 45 "$f.json"
    kill -INT $pid
    wait $pid || true
    "$emu" -delete-avd dev >/dev/null 2>&1
  done
done
python3 -I "$here/post-boot-arms.py" "$out" | tee "$out/report.md"
