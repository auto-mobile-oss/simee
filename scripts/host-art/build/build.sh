#!/usr/bin/env bash
# Builds host ART (dalvikvm, libart and libcore's natives) from AOSP sources, without Soong.
#
#   scripts/host-art/build/build.sh <work dir>   # sources in <dir>/src, build in <dir>/out
#
# Needs git, python3, ninja, clang with libc++ (CC/CXX override the defaults in overrides.json:
# clang-19 on Linux, Xcode's clang on macOS), curl and a JDK 21 (javac, java). The result is
# <dir>/out/bin/dalvikvm, <dir>/out/lib/*, the boot jar <dir>/out/framework/core-all.jar and the
# runtime root <dir>/out/root. run.sh <dir>/out runs it.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
dir=${1:?usage: build.sh <work dir>}
mkdir -p "$dir"
dir=$(cd "$dir" && pwd)
case $(uname -s)-$(uname -m) in
  Linux-x86_64) os=linux_glibc arch=x86_64 cxx=clang++-19 ;;
  Linux-aarch64) os=linux_glibc arch=arm64 cxx=clang++-19 ;;
  Darwin-arm64) os=darwin arch=arm64 cxx=clang++ ;;
  *)
    echo "build.sh: $(uname -s) $(uname -m) isn't supported yet" >&2
    exit 1
    ;;
esac
tree=$("$here/fetch.sh" "$dir/src")
python3 -I "$here/gen.py" --tree "$tree" --out "$dir/out" --os "$os" --arch "$arch" \
  dalvikvm libjavacore libopenjdk libopenjdkjvm libicu_jni libjavacrypto | { grep -v '^skipping' || true; } # gen.py's failure still fails the build
ninja -C "$dir/out"

# R8 for D8 (Java 21 class files need a newer D8 than AOSP's prebuilt at the tag).
r8=$dir/r8-9.6.3.jar
r8_sha256=1b6a1ae2e088c7821256c71e1e5df7b0d0b1e4ed397bede779bfe116754895ac
if [[ ! -f $r8 ]]; then
  curl -fsSL -o "$r8.part" https://dl.google.com/android/maven2/com/android/tools/r8/9.6.3/r8-9.6.3.jar
  echo "$r8_sha256  $r8.part" | shasum -a 256 -c - >/dev/null
  mv "$r8.part" "$r8"
fi
jar=$dir/out/framework/core-all.jar
if [[ ! -f $jar || -n $(find "$tree/libcore" "$tree/external/icu/android_icu4j" "$here/java.py" -newer "$jar" -name '*.java' -o -newer "$jar" -name java.py | head -1) ]]; then
  python3 -I "$here/java.py" --tree "$tree" --out "$dir/out" --r8 "$r8" --cxx "$cxx"
fi
# The D8 scripts/host-art/lib.sh compiles with, where a prebuilt host ART keeps its own.
cp "$r8" "$dir/out/framework/d8.jar"
