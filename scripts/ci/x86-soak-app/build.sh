#!/usr/bin/env bash
# Builds the soak's test app (scripts/ci/x86-soak.py) with the Android SDK's own tools: no Gradle, no downloads, signed with
# a throwaway key made in the output directory.
# Usage: build.sh <out dir>   -> prints <out dir>/soak.apk
# Needs ANDROID_HOME (or ANDROID_SDK_ROOT) with a platform and build-tools, plus javac and keytool.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: build.sh <out dir>}
sdk=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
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
{
  javac -Xlint:-options --release 8 -cp "$jar" -d "$out/classes" "$here"/src/dev/simee/soak/Main.java
  "$tools/aapt2" link -o "$out/base.apk" --manifest "$here/AndroidManifest.xml" -A "$here/assets" -I "$jar"
  "$tools/d8" --lib "$jar" --min-api 26 --output "$out" "$out"/classes/dev/simee/soak/*.class
  (cd "$out" && zip -q -j base.apk classes.dex)
  rm -f "$out/soak.jks"
  keytool -genkeypair -keystore "$out/soak.jks" -storepass soakpass -keypass soakpass -alias soak \
    -keyalg RSA -keysize 2048 -validity 2 -dname "CN=simee soak"
  "$tools/apksigner" sign --ks "$out/soak.jks" --ks-pass pass:soakpass --out "$out/soak.apk" "$out/base.apk"
} >&2
echo "$out/soak.apk"
