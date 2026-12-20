#!/usr/bin/env bash
# run-probe.sh <host-art-dir> <framework-dir> <android.jar> <setup out dir> <native lib> <probe out dir> <mode> [frames warmup step]
# Compiles DrawProbe against <android.jar> (needs hidden APIs for views: Robolectric's android-all),
# then runs it on a host ART the way scripts/host-art/framework-smoke.sh does: the image's framework
# on the boot classpath, layoutlib's libandroid_runtime loaded, build.prop and fonts set first.
set -euo pipefail
src=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$src/../../../.." && pwd)
art=$1 fw=$2 jar=$3 setup=$4 native=$5 res=$6 mode=$7
shift 7
. "$repo/scripts/host-art/lib.sh"
hart_setup "$art" "$fw" "$jar" "$setup" "$native" >&2
rm -rf "$setup/dp"
mkdir -p "$res" "$setup/dp"
javac --release 17 -nowarn -cp "$jar" -d "$setup/dp" "$src"/*.java
java -cp "$art/framework/d8.jar" com.android.tools.r8.D8 --min-api 35 --lib "$jar" \
  --output "$setup/drawprobe.jar" "$setup"/dp/*.class
hart_main "$setup/drawprobe.jar" DrawProbe "$mode" "$res" "$@"
