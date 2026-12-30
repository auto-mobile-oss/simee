#!/usr/bin/env bash
# Repository checks that need an Android phone, on emu's x86 board on KVM:
#
#   scripts/ci/x86-device-checks.sh <simee> <directory with the on-device APKs> <output dir>
#
# `emu` is the one beside <simee>. It makes and boots a device with simee, runs scripts/plan-screens-check.sh
# on it (#5476), and shuts it down. It accepts no license: SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1 in the
# environment does (docs/cli.md).
set -euo pipefail
usage="usage: x86-device-checks.sh <simee> <APK dir> <output dir>"
simee=$(realpath "${1:?$usage}") apks=$(realpath "${2:?$usage}") out=${3:?$usage}
sdk=${ANDROID_HOME:?} avds=${ANDROID_AVD_HOME:?}
here=$(cd "$(dirname "$0")/.." && pwd)
device=checks pid=''
mkdir -p "$out"
# Only the device this script booted, by the PID read from its command line.
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true; cp "$avds/$device.avd/simee/emu.log" "$out/" 2>/dev/null || true' EXIT

"$(dirname "$simee")/emu" -provision 36 -tag google_apis -abi x86_64 >"$out/provision.txt" 2>&1 || { tail -3 "$out/provision.txt" && exit 1; }
"$sdk/platform-tools/adb" start-server >/dev/null 2>&1
timeout 60 "$simee" create "$device" --platform android --system-image 36
timeout 400 "$simee" boot "$device"
pid=$(pgrep -o -f -- "/emu -avd $device ")

timeout 600 "$here/plan-screens-check.sh" "$simee" "$device" android "$apks/prototype-app-shell-base-debug.apk" 2>&1 | tee "$out/plan-screens.txt"

timeout 60 "$simee" shutdown "$device"
pid=''
