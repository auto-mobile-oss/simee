#!/usr/bin/env bash
# Builds the desktop window as a macOS app bundle with simee's icon (assets/brand/macos/simee.icns),
# so the Dock and Finder show the mark: desktop/target/release/simee.app.
#
#   scripts/desktop-app.sh          # build the bundle and print its path
#   scripts/desktop-app.sh --open   # and open it
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cargo build --release --manifest-path "$root/desktop/Cargo.toml"

release=$root/desktop/target/release
app=$release/simee.app
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/desktop/Cargo.toml" | head -n 1)
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$release/simee-desktop" "$app/Contents/MacOS/simee-desktop"
cp "$root/assets/brand/macos/simee.icns" "$app/Contents/Resources/simee.icns"
# The template carries the privacy usage strings macOS requires before it will show a prompt (a
# process asking for the camera without NSCameraUsageDescription is killed by TCC).
sed "s/@VERSION@/$version/g" "$root/assets/macos/Info.plist.in" >"$app/Contents/Info.plist"
echo "$app"
if [[ ${1:-} == --open ]]; then
  open "$app"
fi
