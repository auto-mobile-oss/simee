#!/usr/bin/env bash
# Builds the lifecycle benchmark's test app with the Android SDK's own tools (no Gradle, no
# downloads), signed with a throwaway key made in the output directory.
# Usage: build.sh <out dir>   -> prints <out dir>/lifecycle.apk
# Needs ANDROID_HOME (or ANDROID_SDK_ROOT, or ~/Library/Android/sdk, ~/Android/Sdk) with a platform
# and build-tools, plus javac and keytool.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir>}
sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
for d in "$HOME/Library/Android/sdk" "$HOME/Android/Sdk"; do
  [ -n "$sdk" ] || { [ -d "$d" ] && sdk=$d; }
done
[ -d "$sdk" ] || {
  echo "build.sh: no Android SDK (set ANDROID_HOME)" >&2
  exit 1
}
# The newest installed build-tools and the newest platform with an android.jar.
tools=$(find "$sdk/build-tools" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | sort -V | tail -n 1)
jar=$(find "$sdk/platforms" -name android.jar 2>/dev/null | sort -V | tail -n 1)
[ -n "$tools" ] && [ -n "$jar" ] || {
  echo "build.sh: $sdk needs build-tools and a platform" >&2
  exit 1
}
mkdir -p "$out/classes"
javac --release 8 -cp "$jar" -d "$out/classes" "$here"/src/dev/simee/lifecycle/Main.java 2>/dev/null ||
  javac -cp "$jar" -d "$out/classes" "$here"/src/dev/simee/lifecycle/Main.java
"$tools/aapt2" link -o "$out/base.apk" --manifest "$here/AndroidManifest.xml" -I "$jar" >/dev/null
"$tools/d8" --lib "$jar" --output "$out" "$out"/classes/dev/simee/lifecycle/*.class
(cd "$out" && zip -q -j base.apk classes.dex)
keytool -genkeypair -keystore "$out/bench.jks" -storepass benchpass -keypass benchpass -alias bench \
  -keyalg RSA -keysize 2048 -validity 2 -dname "CN=simee bench" >/dev/null 2>&1
"$tools/apksigner" sign --ks "$out/bench.jks" --ks-pass pass:benchpass --out "$out/lifecycle.apk" "$out/base.apk"
echo "$out/lifecycle.apk"
