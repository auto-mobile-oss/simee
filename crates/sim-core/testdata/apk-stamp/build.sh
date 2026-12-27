#!/bin/sh
# Builds template.apk: a small stand-in for ondevice/android/prototype-app-shell's APK, with that
# app's own resources, capabilities.json and merged manifest, but no code. `apk_stamp`'s tests stamp it,
# and check their signature verifier against its signature, which is apksigner's (v2 and v3).
# Overrides: ANDROID_HOME, BUILD_TOOLS (37.0.0), PLATFORM (android-37.0).
set -eu
D=$(cd "$(dirname "$0")" && pwd)
SHELL_APP=$D/../../../../ondevice/android/prototype-app-shell
S=${ANDROID_HOME:-$HOME/Library/Android/sdk}
BT=$S/build-tools/${BUILD_TOOLS:-37.0.0}
AJ=$S/platforms/${PLATFORM:-android-37.0}/android.jar
O=$(mktemp -d)
trap 'rm -rf "$O"' EXIT
"$BT/aapt2" compile --dir "$SHELL_APP/src/main/res" -o "$O/shell.zip"
"$BT/aapt2" compile --dir "$D/res" -o "$O/fixture.zip"
"$BT/aapt2" link -o "$O/base.apk" --manifest "$D/AndroidManifest.xml" -I "$AJ" "$O/shell.zip" "$O/fixture.zip"
mkdir -p "$O/x/assets" "$O/x/lib/arm64-v8a"
cp "$SHELL_APP/src/base/assets/capabilities.json" "$O/x/assets/"
cp "$SHELL_APP/stamp-points.json" "$D/"
printf 'not code' >"$O/x/classes.dex"
# Stored, as a real APK's native libraries are, so that its page alignment is checked.
printf 'not a library' >"$O/x/lib/arm64-v8a/libfixture.so"
(cd "$O/x" && TZ=UTC touch -t 201001010000 classes.dex assets/* lib/*/* && zip -q -X ../base.apk classes.dex assets/capabilities.json && zip -q -X -0 ../base.apk lib/arm64-v8a/libfixture.so)
"$BT/zipalign" -f -P 16 4 "$O/base.apk" "$O/aligned.apk"
# A throwaway key, made per build and never kept.
keytool -genkeypair -keystore "$O/debug.jks" -storepass android -keypass android -alias k -keyalg RSA \
  -keysize 2048 -validity 3650 -dname "CN=apk-stamp fixture" >/dev/null 2>&1
"$BT/apksigner" sign --v1-signing-enabled false --v2-signing-enabled true --v3-signing-enabled true \
  --ks "$O/debug.jks" --ks-pass pass:android --out "$D/template.apk" "$O/aligned.apk"
rm -f "$D/template.apk.idsig"
"$BT/apksigner" verify "$D/template.apk"
echo "$D/template.apk"
