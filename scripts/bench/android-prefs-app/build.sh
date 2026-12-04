#!/usr/bin/env bash
# Builds the prefs test app with the Android SDK's own tools (javac, aapt2, d8, zipalign, apksigner: no
# Gradle, no downloads), signed with a throwaway debug key.
# Usage: build.sh <out dir>   -> prints <out dir>/prefsbench.apk
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir>}
sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
[ -d "$sdk" ] || { echo "build.sh: set ANDROID_HOME to the Android SDK" >&2; exit 1; }
bt=$(ls -d "$sdk"/build-tools/* | sort -V | tail -1)
jar=$(ls -d "$sdk"/platforms/android-*/android.jar | sort -V | tail -1)
mkdir -p "$out/classes"
javac --release 17 -cp "$jar" -d "$out/classes" "$here"/src/dev/simee/prefsbench/*.java
"$bt/d8" --lib "$jar" --min-api 26 --output "$out" "$out"/classes/dev/simee/prefsbench/*.class
"$bt/aapt2" link --manifest "$here/AndroidManifest.xml" -I "$jar" -o "$out/unsigned.apk" >&2
(cd "$out" && zip -q -j unsigned.apk classes.dex)
"$bt/zipalign" -f 4 "$out/unsigned.apk" "$out/aligned.apk"
keytool -genkeypair -keystore "$out/debug.jks" -storepass android -keypass android -alias k -keyalg RSA \
  -keysize 2048 -validity 30 -dname "CN=simee bench" >/dev/null 2>&1
"$bt/apksigner" sign --ks "$out/debug.jks" --ks-pass pass:android --out "$out/prefsbench.apk" "$out/aligned.apk"
echo "$out/prefsbench.apk"
