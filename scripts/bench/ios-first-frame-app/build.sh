#!/usr/bin/env bash
# Builds the first-frame test app for the iOS simulator with swiftc and metal (no Xcode project), ad-hoc signed.
# Needs Xcode's Metal toolchain.
# Usage: build.sh <out dir>   -> prints <out dir>/FirstFrame.app
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir>}
sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
app="$out/FirstFrame.app"
mkdir -p "$app"
xcrun --sdk iphonesimulator swiftc -O -parse-as-library -target "$(uname -m)-apple-ios17.0-simulator" -sdk "$sdk" \
  "$here/FirstFrame.swift" -o "$app/FirstFrame"
# Shaders built beforehand, as Xcode does: host_app's confined shader compiler can't build them from source in the app.
xcrun --sdk iphonesimulator metal -target air64-apple-ios17.0-simulator "$here/Green.metal" -o "$app/default.metallib"
cp "$here/Info.plist" "$app/Info.plist"
codesign -s - -f "$app" >/dev/null 2>&1
echo "$app"
