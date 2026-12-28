#!/usr/bin/env bash
# Builds the sample app for a simulator with swiftc (no Xcode project).
# Usage: build.sh <out dir> [debug|release] [ios|tvos|watchos|xros]
#   -> <out dir>/UpdatesSample-<config>.app (UpdatesSample-<platform>-<config>.app for the last three)
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir> [debug|release]}
config=${2:-debug}
platform=${3:-ios}
case "$config" in
  debug) opt=(-Onone -g) ;;
  release) opt=(-O) ;;
  *)
    echo "build.sh: config is debug or release" >&2
    exit 2
    ;;
esac
case "$platform" in
  ios) name=iphonesimulator target=ios17.0 supported=iPhoneSimulator ;;
  tvos) name=appletvsimulator target=tvos17.0 supported=AppleTVSimulator ;;
  watchos) name=watchsimulator target=watchos10.0 supported=WatchSimulator ;;
  xros) name=xrsimulator target=xros1.0 supported=XRSimulator ;;
  *)
    echo "build.sh: platform is ios, tvos, watchos or xros" >&2
    exit 2
    ;;
esac
sdk=$(xcrun --sdk "$name" --show-sdk-path)
app="$out/UpdatesSample-$config.app"
[[ "$platform" == ios ]] || app="$out/UpdatesSample-$platform-$config.app"
rm -rf "$app"
mkdir -p "$app"
xcrun --sdk "$name" swiftc "${opt[@]}" -parse-as-library \
  -target "$(uname -m)-apple-$target-simulator" -sdk "$sdk" \
  "$here/UpdatesSample.swift" -o "$app/UpdatesSample"
cp "$here/Info.plist" "$app/Info.plist"
if [[ "$platform" != ios ]]; then
  plutil -replace CFBundleSupportedPlatforms -json "[\"$supported\"]" "$app/Info.plist"
  plutil -replace MinimumOSVersion -string "${target//[a-z]/}" "$app/Info.plist"
fi
case "$platform" in
  tvos) plutil -insert UIDeviceFamily -json '[3]' "$app/Info.plist" ;;
  watchos)
    plutil -insert WKApplication -bool true "$app/Info.plist"
    plutil -insert WKWatchOnly -bool true "$app/Info.plist"
    ;;
  xros) plutil -insert UIDeviceFamily -json '[7]' "$app/Info.plist" ;;
  *) ;;
esac
[[ "$config" == debug ]] || strip -x "$app/UpdatesSample"
codesign -s - -f "$app" >/dev/null 2>&1
echo "$app"
