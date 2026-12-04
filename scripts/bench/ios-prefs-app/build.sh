#!/usr/bin/env bash
# Builds the prefs test app for the iOS simulator with swiftc (no Xcode project), ad-hoc signed.
# Usage: build.sh <out dir>   -> prints <out dir>/PrefsProbe.app
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir>}
sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
app="$out/PrefsProbe.app"
mkdir -p "$app"
xcrun --sdk iphonesimulator swiftc -O -target "$(uname -m)-apple-ios17.0-simulator" -sdk "$sdk" \
  "$here/PrefsProbe.swift" -o "$app/PrefsProbe"
cp "$here/Info.plist" "$app/Info.plist"
codesign -s - -f "$app" >/dev/null 2>&1
echo "$app"
