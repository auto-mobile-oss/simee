#!/usr/bin/env bash
# Starts an APK's Activity on host ART (ActivityProof.kt), on Linux x86_64 with an API 35 image.
#
#   scripts/host-art/activity/run.sh <system.img> <apk> <activity class> <out> [--tap TEXT]...
set -euo pipefail
me=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=../lib.sh
. "$me/../lib.sh"
img=$1 apk=$(realpath "$2") activity=$3
mkdir -p "$4"
result=$(realpath "$4")
shift 4
cache=${XDG_CACHE_HOME:-$HOME/.cache}/simee/host-art
hart_fetch "$cache"
fw=$cache/framework-35
[[ -s $fw/bootclasspath.txt ]] || "$me/../extract-framework.sh" "$img" "$fw"
# The class lists host_test pins for this release, instead of finding them one process at a time.
mkdir -p "$cache/setup-35"
data=$(cd "$(dirname "$HART_NATIVE")/../.." && pwd)
python3 -I - "$me/../../../crates/sim-core/src/host_art.rs" "$data" "$cache/setup-35/layoutlib-flags" <<'PY'
import glob, re, sys
source, data, out = sys.argv[1:]
profile = open(source).read().split("static API_35: ApiProfile", 1)[1].split("\n};", 1)[0]
lists = [",".join(re.findall(r'"([^"]+)"', profile.split(k + ": &[", 1)[1].split("]", 1)[0])) for k in ("core_native_classes", "graphics_native_classes")]
icu = glob.glob(data + "/icu/icudt*.dat")[0]
open(out, "w").write(f"-Dicu.data.path={icu} -Dkeyboard_paths={data}/keyboards/Generic.kcm -Dcore_native_classes={lists[0]} -Dgraphics_native_classes={lists[1]}\n")
PY
hart_setup "$HART_ART" "$fw" "$HART_ANDROID_ALL" "$cache/setup-35" "$HART_NATIVE"
java_home=$(java -XshowSettings:properties -version 2>&1 | sed -n 's/^ *java\.home = //p')
cc -shared -fPIC -O1 -I"$java_home/include" -I"$java_home/include/linux" -o "$cache/libnoop.so" "$me/noop.c"
# Framework classes load small JNI libraries of their own; their natives are stubbed too, so any library will do.
mkdir -p "$cache/jni"
for name in stats_jni framework-connectivity-jni framework-connectivity-tiramisu-jni media_jni; do
  cp "$cache/libnoop.so" "$cache/jni/lib$name.so"
done
export HART_JNI=$cache/jni
start=$(date +%s%N)
status=0
hart_main "$me/ActivityProof.dex" simee.host.ActivityProof "$cache/libnoop.so" "$apk" "$activity" "$result" "$@" || status=$?
echo "process: $((($(date +%s%N) - start) / 1000000)) ms, exit $status"
exit "$status"
