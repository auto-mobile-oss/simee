#!/bin/sh
# Builds the Android sample for `audio_event` (#2953) with javac, d8 and aapt2 (no Gradle).
# Usage: build.sh <out dir>   -> <out dir>/audioevents.apk
# Overrides: ANDROID_HOME, BUILD_TOOLS (36.0.0), PLATFORM (android-36).
set -eu
D=$(cd "$(dirname "$0")" && pwd)
O=${1:?usage: build.sh <out dir>}
S=${ANDROID_HOME:-$HOME/Library/Android/sdk}
BT=$S/build-tools/${BUILD_TOOLS:-36.0.0}
AJ=$S/platforms/${PLATFORM:-android-36}/android.jar
mkdir -p "$O/classes"
javac -source 11 -target 11 -cp "$AJ" -d "$O/classes" "$D/src/dev/simee/audioevents/MainActivity.java"
"$BT/d8" --lib "$AJ" --output "$O" "$O"/classes/dev/simee/audioevents/*.class
"$BT/aapt2" link -o "$O/base.apk" --manifest "$D/AndroidManifest.xml" -I "$AJ"
(cd "$O" && zip -q -u base.apk classes.dex)
"$BT/zipalign" -f -p 4 "$O/base.apk" "$O/aligned.apk"
# A throwaway debug key, made per build and never committed.
[ -f "$O/debug.jks" ] || keytool -genkeypair -keystore "$O/debug.jks" -storepass android -keypass android -alias k \
  -keyalg RSA -keysize 2048 -validity 3650 -dname "CN=audioevents" >/dev/null 2>&1
"$BT/apksigner" sign --ks "$O/debug.jks" --ks-pass pass:android --out "$O/audioevents.apk" "$O/aligned.apk"
echo "$O/audioevents.apk"
