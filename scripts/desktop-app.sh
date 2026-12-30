#!/usr/bin/env bash
# Builds the desktop window as a macOS app bundle with simee's icon (assets/brand/macos/simee.icns),
# so the Dock and Finder show the mark: desktop/target/app/release/simee.app. The bundle carries the
# iOS camera shim (shims/ios-camera/build.sh, which needs Xcode's iOS simulator SDK) in
# Contents/MacOS/ios-camera/, beside the executable, where the Camera pane looks for it the way
# the CLI does; the bundle is ad-hoc signed with it inside.
#
# The bundle's executable is built in its own target directory (desktop/target/app), so building
# the app never replaces desktop/target/release/simee-desktop: a `--features tooling` build there
# (Rune's headless flags, `--snap`) survives. The first bundle builds the desktop's dependencies
# once more, into that directory.
#
#   scripts/desktop-app.sh                                  # build the bundle and print its path
#   scripts/desktop-app.sh --open                           # and open it
#   scripts/desktop-app.sh --target x86_64-apple-darwin     # for that target (release.yml):
#                                                           # desktop/target/app/<target>/release/simee.app
set -euo pipefail

open=0
triple=
while [[ $# -gt 0 ]]; do
  case $1 in
    --open) open=1 ;;
    --target)
      triple=${2:?desktop-app: --target needs a target triple}
      shift
      ;;
    *)
      echo "usage: scripts/desktop-app.sh [--open] [--target <triple>]" >&2
      exit 2
      ;;
  esac
  shift
done

root=$(cd "$(dirname "$0")/.." && pwd)
shim_out=$root/target/ios-camera
shims=(libsimee-camera.dylib libsimee-camera-hooks.dylib)

# The shim first: it is the step a host without the simulator SDK fails, and fails in seconds.
if ! "$root/shims/ios-camera/build.sh" "$shim_out" >/dev/null; then
  echo "desktop-app: the iOS camera shim didn't build (shims/ios-camera/build.sh needs Xcode with the iOS simulator SDK;" \
    "set DEVELOPER_DIR to one); simee.app needs it for the Camera pane to feed iOS apps" >&2
  exit 1
fi
target=$root/desktop/target/app
if [[ -n $triple ]]; then
  cargo build --locked --release --manifest-path "$root/desktop/Cargo.toml" --target-dir "$target" --target "$triple"
  release=$target/$triple/release
else
  cargo build --release --manifest-path "$root/desktop/Cargo.toml" --target-dir "$target"
  release=$target/release
fi
app=$release/simee.app
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/desktop/Cargo.toml" | head -n 1)
# What Finder and About show is the release's version; the build above refuses another one too.
release_version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
if [[ -z $version || $version != "$release_version" ]]; then
  echo "desktop-app: desktop/Cargo.toml says version '$version' and Cargo.toml '$release_version': give the desktop the release's version" >&2
  exit 1
fi
rm -rf "$app"
mkdir -p "$app/Contents/MacOS/ios-camera" "$app/Contents/Resources"
cp "$release/simee-desktop" "$app/Contents/MacOS/simee-desktop"
for lib in "${shims[@]}"; do
  cp "$shim_out/$lib" "$app/Contents/MacOS/ios-camera/$lib"
done
cp "$root/assets/brand/macos/simee.icns" "$app/Contents/Resources/simee.icns"
# The template carries the privacy usage strings macOS requires before it will show a prompt (a
# process asking for the camera without NSCameraUsageDescription is killed by TCC).
sed "s/@VERSION@/$version/g" "$root/assets/macos/Info.plist.in" >"$app/Contents/Info.plist"
# A release's bundle (it alone names its target) carries the notices of what it links; the `.dmg` is this bundle.
if [[ -n $triple ]]; then
  cp "$root/LICENSE" "$app/Contents/Resources/LICENSE"
  python3 "$root/scripts/release/licenses.py" "$app/Contents/Resources/THIRD_PARTY_LICENSES.txt" \
    --target "$triple" --manifest "$root/desktop/Cargo.toml" >&2
fi
# One ad-hoc signature over the bundle seals the shim (signed by its build) and Info.plist with
# the executable.
codesign -f -s - "$app"
echo "$app"
if [[ $open == 1 ]]; then
  open "$app"
fi
