#!/bin/sh
# Builds leak.apk: a debuggable arm64 app whose JNI library leaks 50 x 4 KiB (leakA) and
# 30 x 8 KiB (leakB) on start, for `mem_leaks` with stacks (#697). No NDK clang needed: a host
# LLVM clang with the NDK sysroot, and the SDK build-tools' lld copied to a file named ld.lld.
# Overrides: ANDROID_HOME, BUILD_TOOLS (35.0.1), NDK (26.1.10909125), PLATFORM (android-35), CLANG.
set -eu
D=$(cd "$(dirname "$0")" && pwd)
S=${ANDROID_HOME:-$HOME/Library/Android/sdk}
BT=$S/build-tools/${BUILD_TOOLS:-35.0.1}
host=$(uname -s | tr '[:upper:]' '[:lower:]')-x86_64
SR=$S/ndk/${NDK:-26.1.10909125}/toolchains/llvm/prebuilt/$host/sysroot
AJ=$S/platforms/${PLATFORM:-android-35}/android.jar
CLANG=${CLANG:-clang}
O=$D/out
rm -rf "$O"
mkdir -p "$O/lib/arm64-v8a" "$O/classes" "$O/bin"
# build-tools' `lld` is a wrapper that runs `lld-bin/lld` beside it; link the real one as ld.lld.
if [ -x "$BT/lld-bin/lld" ]; then ln -s "$BT/lld-bin/lld" "$O/bin/ld.lld"; else cp "$BT/lld" "$O/bin/ld.lld"; fi
"$CLANG" --target=aarch64-linux-android34 --sysroot="$SR" -O1 -g -fPIC -shared -fuse-ld="$O/bin/ld.lld" -nostdlib \
  -L"$SR/usr/lib/aarch64-linux-android/34" -lc -ldl -o "$O/lib/arm64-v8a/libleak.so" "$D/jni/leak.c"
javac -source 8 -target 8 -cp "$AJ" -d "$O/classes" "$D/src/com/rl01/leak/MainActivity.java"
"$BT/d8" --lib "$AJ" --output "$O" "$O"/classes/com/rl01/leak/*.class
"$BT/aapt2" link -o "$O/base.apk" --manifest "$D/AndroidManifest.xml" -I "$AJ"
cd "$O"
zip -q -u base.apk classes.dex
zip -q -r base.apk lib
"$BT/zipalign" -f -p 4 base.apk aligned.apk
# A throwaway debug key, made per build and never committed.
keytool -genkeypair -keystore "$O/debug.jks" -storepass android -keypass android -alias k -keyalg RSA \
  -keysize 2048 -validity 3650 -dname "CN=leakapp" >/dev/null 2>&1
"$BT/apksigner" sign --ks "$O/debug.jks" --ks-pass pass:android --out "$D/leak.apk" aligned.apk
echo "$D/leak.apk"
