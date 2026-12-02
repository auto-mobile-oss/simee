#!/usr/bin/env bash
# Builds the safe-area probe for the iOS simulator (arm64), with the Xcode toolchain only (xcrun
# clang; nothing is downloaded), ad-hoc signed. scripts/ios-safe-areas.sh runs it (#1511).
#
#   shims/ios-safe-area/build.sh [OUT_DIR]     # default: target/ios-safe-area
#
#   OUT_DIR/SafeAreaProbe.app   bundle id dev.simee.safeareaprobe
set -euo pipefail

here=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
out=${1:-$here/../../target/ios-safe-area}
# shellcheck source=../../scripts/xcode-env.sh
. "$here/../../scripts/xcode-env.sh"
mkdir -p -- "$out/SafeAreaProbe.app"
out=$(cd -- "$out" && pwd)
xcrun --sdk iphonesimulator clang -target arm64-apple-ios17.0-simulator -O2 -Wall -Werror -fobjc-arc \
  -framework Foundation -framework UIKit "$here/main.m" -o "$out/SafeAreaProbe.app/SafeAreaProbe"
cp -- "$here/Info.plist" "$out/SafeAreaProbe.app/Info.plist"
codesign -f -s - "$out/SafeAreaProbe.app" 2>/dev/null
echo "$out/SafeAreaProbe.app"
