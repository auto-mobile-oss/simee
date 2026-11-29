#!/usr/bin/env bash
# Builds the sample app for the iOS simulator with swiftc (no Xcode project).
# Usage: build.sh <out dir> [debug|release]   -> <out dir>/UpdatesSample-<config>.app
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir> [debug|release]}
config=${2:-debug}
case "$config" in
  debug) opt=(-Onone -g) ;;
  release) opt=(-O) ;;
  *)
    echo "build.sh: config is debug or release" >&2
    exit 2
    ;;
esac
sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
app="$out/UpdatesSample-$config.app"
rm -rf "$app"
mkdir -p "$app"
xcrun --sdk iphonesimulator swiftc "${opt[@]}" -parse-as-library \
  -target "$(uname -m)-apple-ios17.0-simulator" -sdk "$sdk" \
  "$here/UpdatesSample.swift" -o "$app/UpdatesSample"
cp "$here/Info.plist" "$app/Info.plist"
[[ "$config" == debug ]] || strip -x "$app/UpdatesSample"
codesign -s - -f "$app" >/dev/null 2>&1
echo "$app"
