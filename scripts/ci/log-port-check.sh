#!/usr/bin/env bash
# Whether an image's log goes through its port, and whole (#2720): <emu> <api> <tag> <output dir>
set -uo pipefail
emu=$1 api=$2 tag=$3 out=$4
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/log-port-avd
mkdir -p "$ANDROID_AVD_HOME"
adb="$ANDROID_HOME/platform-tools/adb -s emulator-5554"
"$emu" -provision "$api" -tag "$tag" -abi x86_64 >"$out/provision.log" 2>&1 || {
  tail -5 "$out/provision.log"
  exit 1
}
"$emu" -provision-renderer >/dev/null 2>&1
image=$(find "$ANDROID_HOME/system-images" -name system.img -printf '%h\n' | head -1)
for way in stock port; do
  "$emu" -create-avd dev -sysdir "$image" -cores 4 -memory 2048 -no-golden >"$out/create.log" 2>&1
  EMU_GUEST_LOG=$way setsid "$emu" -avd dev -port 5554 -no-window -no-audio -no-boot-anim -accel on -verbose -logcat '*:I' -logcat-output "$out/$way.txt" >"$out/$way.log" 2>&1 </dev/null &
  pid=$!
  for _ in $(seq 1500); do
    grep -q '^emu: boot completed' "$out/$way.log" && break
    kill -0 $pid 2>/dev/null || break
    sleep 0.2
  done
  sleep 20
  timeout 60 $adb wait-for-device
  mark="the last line of $way $RANDOM"
  $adb shell "log -t LogPort 'first	tab
second line'; log -t LogPort '$mark'" || true
  before=$($adb emu rotation 2>&1 | head -1 | tr -d '\r')
  $adb shell cmd window user-rotation lock 1 >/dev/null 2>&1
  sleep 4
  after=$($adb emu rotation 2>&1 | head -1 | tr -d '\r')
  prop=$($adb shell 'getprop vendor.qemu.vport.modem; ls /dev/vport*p11' 2>&1 | tr -d '\r' | paste -sd' ')
  kill -INT $pid
  wait $pid
  cat "$out/$way.txt".1 "$out/$way.txt" >"$out/all" 2>/dev/null || cp "$out/$way.txt" "$out/all"
  echo "$api $tag $way: $(grep -o 'boot completed in.*' "$out/$way.log"); port [$prop]; lines $(wc -l <"$out/all"), with a carriage return $(grep -c $'\r' "$out/all"); last line there $(grep -c "$mark" "$out/all"), test lines $(grep -c 'LogPort' "$out/all"); denied $(grep -c 'avc: *denied.*logpersist' "$out/all"); rotation $before -> $after; dropped$(grep -o 'fell behind).*' "$out/$way.log" | cut -d: -f2); exits $(grep -A4 'stopped after' "$out/$way.log" | grep -o 'mmio_write=[0-9]*' | cut -d= -f2 | paste -sd+ | bc)"
  grep -m2 'avc: *denied.*logpersist' "$out/all"
  "$emu" -delete-avd dev >/dev/null 2>&1
done | tee "$out/report.txt"
