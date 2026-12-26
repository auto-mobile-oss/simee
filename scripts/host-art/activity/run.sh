#!/usr/bin/env bash
# Starts an APK's Activity on host ART (ActivityProof.kt), on Linux x86_64 with an API 35 image.
#
#   scripts/host-art/activity/run.sh <system.img> <apk> <activity class> <out> [--tap TEXT]...
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=../lib.sh
. "$here/../lib.sh"
img=$1 apk=$(realpath "$2") activity=$3
mkdir -p "$4"
result=$(realpath "$4")
shift 4
cache=${XDG_CACHE_HOME:-$HOME/.cache}/simee/host-art
hart_fetch "$cache"
fw=$cache/framework-35
[[ -s $fw/bootclasspath.txt ]] || "$here/../extract-framework.sh" "$img" "$fw"
hart_setup "$HART_ART" "$fw" "$HART_ANDROID_ALL" "$cache/setup-35" "$HART_NATIVE"
java_home=$(java -XshowSettings:properties -version 2>&1 | sed -n 's/^ *java\.home = //p')
cc -shared -fPIC -O1 -I"$java_home/include" -I"$java_home/include/linux" -o "$cache/libnoop.so" "$here/noop.c"
start=$(date +%s%N)
status=0
hart_main "$here/ActivityProof.dex" simee.host.ActivityProof "$cache/libnoop.so" "$apk" "$activity" "$result" "$@" || status=$?
echo "process: $((($(date +%s%N) - start) / 1000000)) ms, exit $status"
exit "$status"
