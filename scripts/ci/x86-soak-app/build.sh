#!/usr/bin/env bash
# Builds the soak's test app (scripts/ci/x86-soak.py) with the Android SDK's own tools: no Gradle, no downloads, signed with
# a throwaway key made in the output directory.
# Usage: build.sh <out dir>   -> prints <out dir>/soak.apk
# Needs ANDROID_HOME (or ANDROID_SDK_ROOT) with a platform and build-tools, javac and keytool, and clang with ld.lld (CLANG names
# another clang). ABI=arm64-v8a builds start.c for a Mac's devices.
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
abi=${ABI:-x86_64}
case $abi in
  x86_64) target=(--target=x86_64-linux-android30) ;;
  arm64-v8a) target=(--target=aarch64-linux-android30 -mno-outline-atomics) ;;
  *)
    echo "build.sh: ABI=$abi" >&2
    exit 1
    ;;
esac
mkdir -p "$out/classes" "$out/stubs" "$out/lib/$abi"
{
  # start.c without the NDK: empty libraries with the names of Android's have the device's linker load those.
  link=("${CLANG:-clang}" "${target[@]}" -O2 -fPIC -shared -nostdlib -fuse-ld=lld "-Wl,-z,max-page-size=16384")
  for name in c dl; do "${link[@]}" -Wl,-soname,"lib$name.so" -x c /dev/null -o "$out/stubs/lib$name.so"; done
  "${link[@]}" -std=c11 -Wall -Wextra -Werror -ffreestanding -nostdlibinc -fno-strict-aliasing -fvisibility=hidden -Wl,-soname,libstart.so \
    "$here/start.c" -Wl,--no-as-needed "$out/stubs/libc.so" "$out/stubs/libdl.so" -o "$out/lib/$abi/libstart.so"
  javac -Xlint:-options --release 8 -cp "$jar" -d "$out/classes" "$here"/src/dev/simee/soak/*.java
  "$tools/aapt2" link -o "$out/base.apk" --manifest "$here/AndroidManifest.xml" -A "$here/assets" -I "$jar"
  "$tools/d8" --lib "$jar" --min-api 26 --output "$out" "$out"/classes/dev/simee/soak/*.class
  (cd "$out" && zip -q -j base.apk classes.dex && zip -q -r base.apk "lib/$abi")
  rm -f "$out/soak.jks"
  keytool -genkeypair -keystore "$out/soak.jks" -storepass soakpass -keypass soakpass -alias soak \
    -keyalg RSA -keysize 2048 -validity 2 -dname "CN=simee soak"
  "$tools/apksigner" sign --ks "$out/soak.jks" --ks-pass pass:soakpass --out "$out/soak.apk" "$out/base.apk"
} >&2
echo "$out/soak.apk"
