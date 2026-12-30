#!/usr/bin/env bash
# Builds the libraries of this directory for x86-64 Android with the NDK, as the loader's tests load them:
#   NDK=/path/to/android-ndk-r27c ./build.sh          (writes here)
#   NDK=... OUT=/some/directory ./build.sh            (writes there: what the test compares with)
# The committed files were made with NDK r27c (27.2.12479018) and this script:
#   libfixture.so  API level 21 (thread-local variables are emulated below 29)
#   libtls.so      API level 29 (thread-local variables are the ELF's own)
#   libcpp.so      API level 29, with the C++ runtime inside it
#   libjnidemo.so  API level 29, with the C++ runtime inside it: the library of host_app's fixture app (jnidemo.cpp)
# Run it again after a change of a source and commit both. `the_fixtures_are_what_build_sh_makes` says when they differ,
# if NDK is set.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${OUT:-$here}
ndk=${NDK:?set NDK to the directory of the NDK}
bin=$ndk/toolchains/llvm/prebuilt/linux-x86_64/bin
build() { # source, library, api level
  "$bin/x86_64-linux-android$3-clang" -shared -fPIC -Os -fstack-protector-all -fvisibility=hidden -Wl,--gc-sections -Wl,--build-id=none \
    -Wl,-soname,"$2" -o "$out/$2" "$here/$1"
}
build fixture.c libfixture.so 21
build tls.c libtls.so 29
"$bin/x86_64-linux-android29-clang++" -shared -fPIC -Oz -fstack-protector-strong -fvisibility=hidden -fvisibility-inlines-hidden -static-libstdc++ \
  -Wl,--gc-sections -Wl,--strip-all -Wl,--exclude-libs=ALL -Wl,--build-id=none -Wl,-soname,libcpp.so -o "$out/libcpp.so" "$here/cpp.cpp"
"$bin/x86_64-linux-android29-clang++" -shared -fPIC -Os -fvisibility=hidden -static-libstdc++ -fstack-protector-strong \
  -Wl,--gc-sections -Wl,--strip-all -Wl,--exclude-libs=ALL -Wl,--build-id=none -Wl,-soname,libjnidemo.so -o "$out/libjnidemo.so" "$here/jnidemo.cpp" -llog
