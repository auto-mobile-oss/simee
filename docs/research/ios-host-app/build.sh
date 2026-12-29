#!/bin/bash
# Builds everything here into $O. Run it through `waaagh build run`.
set -euo pipefail
cd "$(dirname "$0")" || exit 1
. ./env.sh
S="xcrun -sdk iphonesimulator"
A=$O/HostApp.app
mkdir -p "$A"
xcrun -sdk macosx clang launch.c -o "$O/launch"
$S clang -target $T hello.c -o "$O/hello"
$S clang -target $T -dynamiclib compiler.c -o "$O/compiler.dylib"
$S clang -target $T -dynamiclib services.c -o "$O/services.dylib"
$S clang -target $T -dynamiclib -fobjc-arc -Wl,-undefined,dynamic_lookup -framework Foundation -framework UIKit -framework QuartzCore -framework Metal fakes.m probe.m unavailable.m -o "$O/fakes.dylib"
$S swiftc -parse-as-library -target $T view.swift -o "$O/view"
$S swiftc -parse-as-library -target $T App.swift -o "$A/HostApp"
G=$O/Gallery.app
mkdir -p "$G"
sed 's/HostApp/Gallery/g; s/dev.simee.hostapp/dev.simee.hostgallery/' Info.plist >"$G/Info.plist"
$S swiftc -parse-as-library -target $T Gallery.swift -o "$G/Gallery"
codesign -s - -f "$G" 2>/dev/null
$S clang -target $T -fobjc-arc -framework UIKit -framework QuartzCore -framework Metal -framework CoreGraphics -framework IOSurface metal.m -o "$O/metal"
$S clang -target $T printenv.c -o "$O/printenv"
$S clang -target $T -fobjc-arc -framework UIKit classes.m -o "$O/classes"
$S clang -target $T -fobjc-arc -framework UIKit uses.m -o "$O/uses"
cp Info.plist "$A/Info.plist"
codesign -s - -f "$A" 2>/dev/null
