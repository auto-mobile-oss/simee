#!/usr/bin/env bash
# The runs behind the report: 5 fresh processes per (runtime, mode), 300 measured frames after 100
# warm-up frames, one result JSON each under <results>/<runtime>/<mode>-<n>/.
#   runtime "own":      simee's own host ART 16 build (scripts/host-art/build), API 36 image,
#                       layoutlib-runtime 16.0.1; views use shim.c (libshim.so) and FRAMEWORK_RES
#   runtime "prebuilt": R8's host ART 15, API 35 image, layoutlib-runtime 15.0.1 (canvas; views fail)
# Paths are the ones of this run; see README.md for how each piece was made.
set -uo pipefail
src=$(cd "$(dirname "$0")" && pwd)
res=${1:?usage: run-all.sh <results dir>}
C=$HOME/.cache/simee/host-art
. /tmp/env36.sh # SIMEE_HOST_ART_PLAIN_JNI, FRAMEWORK_RES, SHIM_LIB, SHIM_PROPS for the API 36 set
own() { "$src/run-probe.sh" /tmp/hartbuild/out /tmp/fw36 "$C/android-all-15.jar" /tmp/run36 \
  /tmp/ll16/data/linux/lib64/libandroid_runtime.so "$@"; }
prebuilt() { ( unset SHIM_LIB SHIM_PROPS FRAMEWORK_RES SIMEE_HOST_ART_PLAIN_JNI
  FRAMEWORK_RES=$C/framework-AE3A.240806.019-35-default/system/framework/framework-res.apk \
  "$src/run-probe.sh" "$C/host/art-15.0.0-beta2" "$C/framework-AE3A.240806.019-35-default" "$C/android-all-15.jar" \
  "$C/run-AE3A.240806.019-35-default" "$C/layoutlib-15.0.1/data/linux/lib64/libandroid_runtime.so" "$@" ); }
for n in 1 2 3 4 5; do
  for mode in canvas views; do
    own "$res/own/$mode-$n" $mode 300 100 > "$res/own-$mode-$n.log" 2>&1
    prebuilt "$res/prebuilt/$mode-$n" $mode 300 100 > "$res/prebuilt-$mode-$n.log" 2>&1
  done
done
