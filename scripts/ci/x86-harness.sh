#!/usr/bin/env bash
# AutoMobile's harness (scripts/automobile-harness-android.sh) on one form factor, on emu's x86 board on
# KVM (#4823), with graphics:
#
#   scripts/ci/x86-harness.sh <emu> <simee> <phone|tablet|foldable|tv|watch|auto|container> <auto-mobile checkout> <output dir>
#
# `container` is a phone in a container instead (`emu -backend container`, #210), on either architecture: Android 15
# from simee's pinned image. It needs what .github/workflows/container-launch.yml sets up, and adb in ANDROID_HOME.
#
# The image is Google's API 36 one for the form factor (the car's is 36.1), the AVD the one `simee
# create --form-factor` makes. Prints
# a line per step with the form factor in front, then a table with what each failure means
# (x86-harness-verdict.py, x86-harness-expected.tsv), and fails on a failure that list doesn't expect.
# <output dir>/result.tsv is the row for the table of all form factors.
set -euo pipefail
usage="usage: x86-harness.sh <emu> <simee> <form factor> <auto-mobile checkout> <output dir>"
emu=$(realpath "${1:?$usage}") simee=$(realpath "${2:?$usage}")
ff=${3:?$usage} am=$(realpath "${4:?$usage}") out=${5:?$usage}
here=$(cd "$(dirname "$0")" && pwd)
port=5554 api=36 board=native kind=$ff
case $ff in
  phone | tablet | foldable) tag=google_apis ;;
  tv) tag=android-tv ;;
  watch) tag=android-wear-signed ;;
  auto) api=36.1 tag=android-automotive ;;
  container) api=35 tag=default board=container kind=phone ;;
  *)
    echo "$usage" >&2
    exit 2
    ;;
esac
mkdir -p "$out/tmp"
out=$(cd "$out" && pwd)
export EMU_X86_BOARD=native
adb=${ANDROID_HOME:?}/platform-tools/adb
fail() {
  echo "::error::$ff: $1"
  printf '%s\t%s\t%s\t-\t-\t-\t-\t%s\n' "$ff" "$board" "${boot_s:--}" "$1" >"$out/result.tsv"
  exit 1
}
pid=
cleanup() {
  [ -n "$pid" ] || return 0
  kill -INT "$pid" 2>/dev/null || true
  for _ in $(seq 100); do
    kill -0 "$pid" 2>/dev/null || return 0
    sleep 0.2
  done
  kill -KILL "$pid" 2>/dev/null || true
}
trap cleanup EXIT

echo "::group::$ff: android-$api $tag"
[ "$board" = container ] || "$emu" -provision "$api" -tag "$tag" -abi x86_64
# AutoMobile lists the AVDs with the SDK's `emulator`, which is simee here (scripts/sdk-shim.sh signs
# the binary, so it runs on a Mac only).
mkdir -p "$ANDROID_HOME/emulator"
cp "$emu" "$ANDROID_HOME/emulator/emulator"
printf 'Pkg.Path=emulator\nPkg.Desc=simee\nPkg.Revision=0.1.0\n' >"$ANDROID_HOME/emulator/source.properties"
if [ "$board" = container ]; then
  "$emu" -create-avd "$ff" -backend container
else
  "$simee" create "$ff" --platform android --system-image "system-images;android-$api;$tag;x86_64" --form-factor "$ff"
fi
config=${ANDROID_AVD_HOME:?}/$ff.avd/config.ini
# Half the runner's CPUs: the renderer draws on the others.
sed -i.orig -E '/^hw\.(ramSize|cpu\.ncore)=/d' "$config"
printf 'hw.ramSize=2048\nhw.cpu.ncore=2\n' >>"$config"
cp "$config" "$out/"
"$adb" start-server
echo "::endgroup::"

# CI is set, which would boot the lite profile. gRPC is for the audio tools.
args=(-grpc 8554 -accel on -profile full -logcat-output "$out/logcat")
[ "$board" != container ] || args=(-grpc 8554 -backend container -container-pull)
"$emu" -avd "$ff" -port "$port" "${args[@]}" -verbose >"$out/emu.log" 2>&1 &
pid=$!
boot_s=
for _ in $(seq 240); do
  boot_s=$(grep -aoE 'boot completed in [0-9.]+' "$out/emu.log" | head -1 | grep -oE '[0-9.]+$' || true)
  [ -z "$boot_s" ] || break
  kill -0 "$pid" 2>/dev/null || fail "emu exited before the boot completed: $(tail -1 "$out/emu.log" | cut -c1-200)"
  sleep 1
done
[ -n "$boot_s" ] || fail "no boot in 240 s"
echo "[$ff] booted in $boot_s s on the $board board"
# The first boot's own work, which the first steps would otherwise time out behind.
sleep 30
# A boot that completed has a working adbd. One that adb still calls offline is a failure of emu's adb
# bridge or the guest's adbd, so say what adb had to say and whether a new connection helps, and stop.
# `get-state` of an offline device fails, which must not end this script.
state() { { "$adb" -s "emulator-$port" get-state 2>&1 || true; } | tail -1; }
for _ in $(seq 30); do
  [ "$(state)" != device ] || break
  sleep 1
done
if [ "$(state)" != device ]; then
  # An API 36 watch did this in about one boot in eleven until emu set its USB properties (#5275): the image's own adbd stayed stopped.
  was=$(state)
  "$adb" devices -l 2>&1 | tee "$out/adb-devices.txt" || true
  "$adb" reconnect offline || true
  sleep 5
  now=$(state)
  cp "${TMPDIR:-/tmp}/adb.$(id -u).log" "$out/adb-server.log" || true
  fail "adb has no device a minute after the boot: $was; after adb reconnect offline: $now (compare #5275)"
fi

if [ "$ff" = watch ]; then
  # As on a wrist: on its charger a watch covers every app with the charging screen, then sleeps.
  "$adb" -s "emulator-$port" emu power ac off || fail "the console refused to unplug the charger"
  "$adb" -s "emulator-$port" shell 'settings put system screen_off_timeout 1800000; input keyevent WAKEUP; input keyevent HOME' ||
    fail "adb couldn't wake the watch"
fi

harness=0
TMPDIR=$out/tmp SIMEE=$simee ADB=$adb HARNESS_FORM_FACTOR=$kind HARNESS_FAIL_SHOT=emulator-$port \
  timeout 900 "$here/../automobile-harness-android.sh" "emulator-$port" "$am" 2>&1 |
  tee "$out/harness.txt" | cut -c1-400 | sed -u "s/^/[$ff] /" || harness=${PIPESTATUS[0]}
"$adb" -s "emulator-$port" exec-out 'screencap -p 2>/dev/null' >"$out/end.png" 2>/dev/null || true
kill -0 "$pid" 2>/dev/null || fail "emu ended during the harness: $(tail -1 "$out/emu.log" | cut -c1-200)"
[ "$harness" != 124 ] || fail "the harness didn't finish in 15 minutes"
# Its last total: without it the harness stopped early and coverage.tsv lacks steps.
grep -q '^== simee method steps (called directly' "$out/harness.txt" || fail "the harness stopped early (exit $harness)"
logs=$(sed -nE 's/^logs: (.*) \(coverage: .*/\1/p' "$out/harness.txt" | tail -1)
python3 -I "$here/x86-harness-verdict.py" "$ff" "$logs" "$here/x86-harness-expected.tsv" \
  --board "$board" --boot "$boot_s" --result "$out/result.tsv" ${GITHUB_STEP_SUMMARY:+--markdown "$GITHUB_STEP_SUMMARY"}
[ "$board" != container ] || "$here/container-fingerprint.sh" "$simee" "emulator-$port" "$out"
