#!/usr/bin/env bash
# Builds the two fixture apps of docs/research/ios-screen-identity.md for the iOS simulator, with
# swiftc alone (no Xcode project): ScreenIdSwiftUI.app and ScreenIdUIKit.app in OUT (default
# ./out). Install with `simee install <udid> <app>`; launch with SCREENID_SCRIPT=1 in the app's
# environment (`simee launch <udid> <bundle> --env SCREENID_SCRIPT=1 --nav-reader`) and each walks
# itself through its screens.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-"$here/out"}
sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
for app in ScreenIdSwiftUI ScreenIdUIKit; do
  dir="$out/$app.app"
  rm -rf "$dir"
  mkdir -p "$dir"
  xcrun --sdk iphonesimulator swiftc -parse-as-library -target arm64-apple-ios17.0-simulator -sdk "$sdk" \
    -O -o "$dir/$app" "$here/$app.swift"
  cat >"$dir/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>dev.simee.research.$app</string>
  <key>CFBundleExecutable</key><string>$app</string>
  <key>CFBundleName</key><string>$app</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>MinimumOSVersion</key><string>17.0</string>
  <key>UIDeviceFamily</key><array><integer>1</integer><integer>2</integer></array>
  <key>UILaunchScreen</key><dict/>
  <key>UIApplicationSceneManifest</key><dict><key>UIApplicationSupportsMultipleScenes</key><false/></dict>
  <key>CFBundleSupportedPlatforms</key><array><string>iPhoneSimulator</string></array>
</dict></plist>
PLIST
  codesign -fs - "$dir"
  echo "$dir"
done
