#!/usr/bin/env bash
# Builds the universal-links sample app for the iOS simulator with swiftc (no Xcode project).
# Usage: build.sh <out dir>   -> <out dir>/LinksSample.app
# The entitlements (`applinks:example.test`) go where a simulator build keeps them, as Xcode does:
# the executable's `__TEXT,__entitlements` section. The ad-hoc signature carries none: the host
# refuses to spawn an ad-hoc binary that claims `com.apple.developer.*` (POSIX 162).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir>}
sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
app="$out/LinksSample.app"
rm -rf "$app"
mkdir -p "$app"
xcrun --sdk iphonesimulator swiftc -Onone -g -parse-as-library \
  -target "$(uname -m)-apple-ios17.0-simulator" -sdk "$sdk" \
  -Xlinker -sectcreate -Xlinker __TEXT -Xlinker __entitlements -Xlinker "$here/LinksSample.entitlements" \
  "$here/LinksSample.swift" -o "$app/LinksSample"
cp "$here/Info.plist" "$app/Info.plist"
codesign -s - -f "$app" >/dev/null 2>&1
echo "$app"
