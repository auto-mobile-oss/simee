#!/usr/bin/env bash
# Builds the test's libraries for arm64 Android with the NDK, three ways, into OUT:
#   static/     each with its own C++ runtime
#   shared/     both with the NDK's libc++_shared.so
#   modern/     as shared, for Android 10 and later, where thread_local is the loader's work (PT_TLS, TLS descriptors)
#   build-native.sh NDK OUT
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)/native
tools=$(echo "$1"/toolchains/llvm/prebuilt/*/)
for kind in static shared modern; do
  out=$2/$kind
  mkdir -p "$out"
  api=26
  runtime=(-static-libstdc++)
  shared=false
  if [[ $kind != static ]]; then
    runtime=() # clang++'s default for Android
    shared=true
    cp "${tools}sysroot/usr/lib/aarch64-linux-android/libc++_shared.so" "$out/"
  fi
  if [[ $kind == modern ]]; then api=29; fi
  cc=("${tools}bin/clang++" "--target=aarch64-linux-android$api" -std=c++20 -O2 -shared -fPIC -fstack-protector-strong -Wl,-z,max-page-size=16384 ${runtime[@]+"${runtime[@]}"})
  "${cc[@]}" -Wl,-soname,libpart.so -o "$out/libpart.so" "$here/part.cpp"
  "${cc[@]}" "-DSHARED=$shared" -Wl,-soname,libloadertest.so -o "$out/libloadertest.so" "$here/main.cpp" -L"$out" -lpart -llog -ldl
done
