#!/usr/bin/env bash
# Builds the announcement sample app for the iOS simulator with swiftc (no Xcode project).
# Usage: build.sh <out dir>   -> <out dir>/AnnounceSample.app
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir>}
sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
app="$out/AnnounceSample.app"
rm -rf "$app"
mkdir -p "$app"
xcrun --sdk iphonesimulator swiftc -Onone -g -parse-as-library \
  -target "$(uname -m)-apple-ios17.0-simulator" -sdk "$sdk" \
  "$here/AnnounceSample.swift" -o "$app/AnnounceSample"
cp "$here/Info.plist" "$app/Info.plist"
codesign -s - -f "$app" >/dev/null 2>&1
echo "$app"
