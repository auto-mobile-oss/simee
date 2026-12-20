#!/usr/bin/env bash
# Builds libsimee_host.so (stubs.c, special.c and the generated natives_gen.c) into <out dir>.
#
#   scripts/host-art/app/native/build.sh <framework classes jar> <out dir> <libandroid_runtime.so>
#
# <framework classes jar> is any jar of the image's API level's android.* class files (Robolectric's
# android-all, which also compiles the runner): gen-natives.py reads the native methods from it, and
# stubs those of every class the native runtime's library never names (it registers the rest).
# Needs a JDK (javap, jni.h) and a C compiler.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
jar=${1:?usage: build.sh <framework classes jar> <out dir> <libandroid_runtime.so>}
out=${2:?usage: build.sh <framework classes jar> <out dir> <libandroid_runtime.so>}
runtime=${3:?usage: build.sh <framework classes jar> <out dir> <libandroid_runtime.so>}
mkdir -p "$out"
java_home=${JAVA_HOME:-$(dirname "$(dirname "$(readlink -f "$(command -v javac)")")")}
case $(uname -s) in
  Darwin) plat=darwin lib=libsimee_host.dylib ;;
  *) plat=linux lib=libsimee_host.so ;;
esac
python3 -I "$here/gen-natives.py" --auto "$runtime" "$jar" "$here/classes.txt" "$here/special.txt" >"$out/natives_gen.c"
${CC:-clang} -shared -fPIC -O1 -Wall -Wno-unused-function -I"$here" -I"$java_home/include" -I"$java_home/include/$plat" \
  "$here/stubs.c" "$here/special.c" "$out/natives_gen.c" -o "$out/$lib"
# The property store LD_PRELOADs (DYLD_INSERT_LIBRARIES on a Mac) ahead of the native runtime.
${CC:-clang} -shared -fPIC -O1 -Wall "$here/props.c" -o "$out/${lib/simee_host/simee_props}"
# The JNI libraries of the framework's modules (System.loadLibrary("stats_jni")) whose natives
# gen-natives.py stubs: empty libraries, so the load succeeds and the natives stay the stubs.
mkdir -p "$out/jni"
echo 'int simee_empty;' | ${CC:-clang} -shared -fPIC -x c - -o "$out/jni/empty.so"
while read -r name; do
  [[ -z $name || $name == \#* ]] || cp "$out/jni/empty.so" "$out/jni/${lib/simee_host/$name}"
done <"$here/jni-libs.txt"
echo "$out/$lib"
