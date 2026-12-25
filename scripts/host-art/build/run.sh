#!/usr/bin/env bash
# Runs the host ART build.sh made, with its own boot jar and runtime root.
#
#   scripts/host-art/build/run.sh <out dir> [dalvikvm args...]
#   scripts/host-art/build/run.sh /tmp/hart/out -cp hello.dex Hello
#
# <out dir> is build.sh's <dir>/out, or a directory package.sh's archive unpacks to.
#
# No boot image: the runtime starts from core-all.jar's dex (-Xnoimage-dex2oat). ANDROID_DATA
# (the dalvik-cache) defaults to <out>/root/data.
set -euo pipefail
out=$(cd "${1:?usage: run.sh <out dir> [dalvikvm args...]}" && pwd)
shift
root=$out/root
bcp=$out/framework/core-all.jar
export ANDROID_DATA=${ANDROID_DATA:-$root/data} ANDROID_ROOT=$root/system \
  ANDROID_I18N_ROOT=$root/i18n ANDROID_ART_ROOT=$root/art ANDROID_TZDATA_ROOT=$root/tzdata
mkdir -p "$ANDROID_DATA"
vm=$out/bin/dalvikvm
[[ -x $vm ]] || vm=${vm}64
exec "$vm" -Xbootclasspath:"$bcp" -Xbootclasspath-locations:"$bcp" \
  -Xnoimage-dex2oat "$@"
