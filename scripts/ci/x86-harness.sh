#!/usr/bin/env bash
# AutoMobile's harness (scripts/automobile-harness-android.sh) on one form factor, on emu's x86 board on
# KVM (#4823), with graphics:
#
#   scripts/ci/x86-harness.sh <emu> <simee> <phone|tablet|foldable|tv|watch|auto> <auto-mobile checkout> <output dir>
#
# The image is Google's API 36 one for the form factor (the car's is 36.1), the AVD the one `simee
# create --form-factor` makes. EMU_X86_BOARD=qemu runs it on QEMU's board instead of simee's own. Prints
# a line per step with the form factor in front, then a table with what each failure means
# (x86-harness-verdict.py, x86-harness-expected.tsv), and fails on a failure that list doesn't expect.
# <output dir>/result.tsv is the row for the table of all form factors.
set -euo pipefail
usage="usage: x86-harness.sh <emu> <simee> <form factor> <auto-mobile checkout> <output dir>"
emu=$(realpath "${1:?$usage}") simee=$(realpath "${2:?$usage}")
ff=${3:?$usage} am=$(realpath "${4:?$usage}") out=${5:?$usage}
here=$(cd "$(dirname "$0")" && pwd)
port=5554 api=36
case $ff in
  phone | tablet | foldable) tag=google_apis ;;
  tv) tag=android-tv ;;
  watch) tag=android-wear-signed ;;
  auto) api=36.1 tag=android-automotive ;;
  *)
    echo "$usage" >&2
    exit 2
    ;;
esac
mkdir -p "$out/tmp"
out=$(cd "$out" && pwd)
export EMU_X86_BOARD=${EMU_X86_BOARD:-native}
# A QEMU that can't run: the native board must not look for one.
[ "$EMU_X86_BOARD" = qemu ] || export EMU_QEMU=/nonexistent
adb=${ANDROID_HOME:?}/platform-tools/adb
fail() {
  echo "::error::$ff: $1"
  printf '%s\t%s\t%s\t-\t-\t-\t-\t%s\n' "$ff" "$EMU_X86_BOARD" "${boot_s:--}" "$1" >"$out/result.tsv"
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
"$emu" -provision "$api" -tag "$tag" -abi x86_64
# AutoMobile lists the AVDs with the SDK's `emulator`, which is simee here (scripts/sdk-shim.sh signs
# the binary, so it runs on a Mac only).
mkdir -p "$ANDROID_HOME/emulator"
cp "$emu" "$ANDROID_HOME/emulator/emulator"
printf 'Pkg.Path=emulator\nPkg.Desc=simee\nPkg.Revision=0.1.0\n' >"$ANDROID_HOME/emulator/source.properties"
"$simee" create "$ff" --platform android --system-image "system-images;android-$api;$tag;x86_64" --form-factor "$ff"
config=${ANDROID_AVD_HOME:?}/$ff.avd/config.ini
# Half the runner's CPUs: the renderer draws on the others.
sed -i -E '/^hw\.(ramSize|cpu\.ncore)=/d' "$config"
printf 'hw.ramSize=2048\nhw.cpu.ncore=2\n' >>"$config"
cp "$config" "$out/"
"$adb" start-server
echo "::endgroup::"

# CI is set, which would boot the lite profile. gRPC is for the audio tools.
"$emu" -avd "$ff" -port "$port" -grpc 8554 -accel on -profile full -verbose -logcat-output "$out/logcat" >"$out/emu.log" 2>&1 &
pid=$!
boot_s=
for _ in $(seq 240); do
  boot_s=$(grep -aoE 'boot completed in [0-9.]+' "$out/emu.log" | head -1 | grep -oE '[0-9.]+$' || true)
  [ -z "$boot_s" ] || break
  kill -0 "$pid" 2>/dev/null || fail "emu exited before the boot completed: $(tail -1 "$out/emu.log" | cut -c1-200)"
  sleep 1
done
[ -n "$boot_s" ] || fail "no boot in 240 s"
echo "[$ff] booted in $boot_s s on the $EMU_X86_BOARD board"
# The first boot's own work, which the first steps would otherwise time out behind.
sleep 30
# A boot that completed has a working adbd. One that adb still calls offline is a failure of emu's adb
# bridge or the guest's adbd, so say what adb had to say and whether a new connection helps, and stop.
state() { "$adb" -s "emulator-$port" get-state 2>&1 | tail -1; }
for _ in $(seq 30); do
  [ "$(state)" != device ] || break
  sleep 1
done
if [ "$(state)" != device ]; then
  "$adb" devices -l | tee "$out/adb-devices.txt"
  was=$(state)
  "$adb" reconnect offline || true
  sleep 5
  echo "after adb reconnect offline: $(state)"
  cp "${TMPDIR:-/tmp}/adb.$(id -u).log" "$out/adb-server.log" || true
  fail "adb has no device a minute after the boot: $was; after adb reconnect offline: $(state)"
fi

if [ "$ff" = watch ]; then
  # As on a wrist: on its charger a watch covers every app with the charging screen, then sleeps.
  "$adb" -s "emulator-$port" emu power ac off
  "$adb" -s "emulator-$port" shell 'settings put system screen_off_timeout 1800000; input keyevent WAKEUP; input keyevent HOME'
fi
if [ "$ff" = tv ]; then # TEMPORARY
  "$adb" -s "emulator-$port" shell 'p=com.android.tv.settings; for op in SCHEDULE_EXACT_ALARM CAMERA; do appops get $p $op; appops set $p $op deny; appops get $p $op; dumpsys appops --op $op | grep -B3 -A3 -m3 $p; appops set $p $op default; done; dumpsys package $p | grep -E "userId=|appId=|sharedUser|EXACT_ALARM|targetSdk"; cmd appops get 1000 SCHEDULE_EXACT_ALARM' 2>&1 | sed 's/^/DIAG /'
fi

harness=0
TMPDIR=$out/tmp SIMEE=$simee ADB=$adb HARNESS_FORM_FACTOR=$ff HARNESS_FAIL_SHOT=emulator-$port \
  timeout 900 "$here/../automobile-harness-android.sh" "emulator-$port" "$am" 2>&1 |
  tee "$out/harness.txt" | cut -c1-400 | sed -u "s/^/[$ff] /" || harness=${PIPESTATUS[0]}
"$adb" -s "emulator-$port" exec-out 'screencap -p 2>/dev/null' >"$out/end.png" 2>/dev/null || true
kill -0 "$pid" 2>/dev/null || fail "emu ended during the harness: $(tail -1 "$out/emu.log" | cut -c1-200)"
[ "$harness" != 124 ] || fail "the harness didn't finish in 15 minutes"
# Its last total: without it the harness stopped early and coverage.tsv lacks steps.
grep -q '^== simee method steps (called directly' "$out/harness.txt" || fail "the harness stopped early (exit $harness)"
logs=$(sed -nE 's/^logs: (.*) \(coverage: .*/\1/p' "$out/harness.txt" | tail -1)
python3 -I "$here/x86-harness-verdict.py" "$ff" "$logs" "$here/x86-harness-expected.tsv" \
  --board "$EMU_X86_BOARD" --boot "$boot_s" --result "$out/result.tsv" ${GITHUB_STEP_SUMMARY:+--markdown "$GITHUB_STEP_SUMMARY"}
