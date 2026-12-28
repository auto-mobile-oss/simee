#!/usr/bin/env bash
# Builds the Android microphone sample app with the SDK's tools and kotlinc (no Gradle).
# Usage: build.sh <out dir>   -> <out dir>/MicSample.apk
# KOTLINC names the compiler when it isn't `kotlinc` on PATH; KOTLIN_STDLIB its kotlin-stdlib.jar.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir>}
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
kotlinc=${KOTLINC:-kotlinc}
stdlib=${KOTLIN_STDLIB:-$(dirname "$(command -v "$kotlinc")")/../lib/kotlin-stdlib.jar}
tools=$sdk/build-tools/37.0.0
platform=$sdk/platforms/android-36/android.jar
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"
"$kotlinc" -jvm-target 17 -classpath "$platform:$stdlib" -d "$work/app.jar" "$here/MicSample.kt"
"$tools/d8" --release --min-api 26 --lib "$platform" --output "$work" "$work/app.jar" "$stdlib"
"$tools/aapt2" link --manifest "$here/AndroidManifest.xml" -I "$platform" -o "$work/app.apk"
(cd "$work" && zip -q app.apk classes.dex)
"$tools/zipalign" -f 4 "$work/app.apk" "$out/MicSample.apk"
keytool -genkeypair -keystore "$work/key.jks" -storepass android -alias key -keyalg RSA \
  -dname CN=sample -validity 10000 >/dev/null 2>&1
"$tools/apksigner" sign --ks "$work/key.jks" --ks-pass pass:android "$out/MicSample.apk"
echo "$out/MicSample.apk"
