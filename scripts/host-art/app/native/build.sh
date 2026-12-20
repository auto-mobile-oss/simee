#!/usr/bin/env bash
# Builds libsimee_host.so (stubs.c, special.c and the generated natives_gen.c) into <out dir>.
#
#   scripts/host-art/app/native/build.sh <framework classes jar> <out dir>
#
# <framework classes jar> is any jar of the image's API level's android.* class files (Robolectric's
# android-all, which also compiles the runner): gen-natives.py reads the native methods from it.
# Needs a JDK (javap, jni.h) and a C compiler.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
jar=${1:?usage: build.sh <framework classes jar> <out dir>}
out=${2:?usage: build.sh <framework classes jar> <out dir>}
mkdir -p "$out"
java_home=${JAVA_HOME:-$(dirname "$(dirname "$(readlink -f "$(command -v javac)")")")}
case $(uname -s) in
  Darwin) plat=darwin lib=libsimee_host.dylib ;;
  *) plat=linux lib=libsimee_host.so ;;
esac
python3 -I "$here/gen-natives.py" "$jar" "$here/classes.txt" "$here/special.txt" >"$out/natives_gen.c"
${CC:-clang} -shared -fPIC -O1 -Wall -Wno-unused-function -I"$here" -I"$java_home/include" -I"$java_home/include/$plat" \
  "$here/stubs.c" "$here/special.c" "$out/natives_gen.c" -o "$out/$lib"
echo "$out/$lib"
