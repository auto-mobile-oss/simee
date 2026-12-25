#!/usr/bin/env bash
# Boots an Android system image's framework jars on a prebuilt host ART (no device, no KVM) and
# reports which classes initialize, which natives are missing, and which API calls work.
#
#   scripts/host-art/framework-smoke.sh <host-art-dir> <framework-dir> <android.jar> <out> [native-lib]
#
# <host-art-dir>   an unpacked host ART (docs/research/host-art.md section 2), whose path must
#                  contain /host/, or the out dir of scripts/host-art/build/build.sh (its own
#                  core-all.jar, then the image's bouncycastle, apache-xml and conscrypt).
# <framework-dir>  scripts/host-art/extract-framework.sh's output for the image.
# <android.jar>    any jar with the image's API level's android.* classes, to compile the probe
#                  (the SDK's platforms/android-36/android.jar, or Robolectric's android-all).
# [native-lib]     a host libandroid_runtime to System.load first: layoutlib's, from
#                  com.android.tools.layoutlib:layoutlib-runtime:<v>:linux
#                  (data/linux/lib64/libandroid_runtime.so), of the image's Android release.
#
# The host ART's own libcore, ICU and Conscrypt stay first on the boot classpath (its boot image
# covers them); the image's other boot jars follow, in the image's order.
#
# layoutlib's JNI_OnLoad registers only the classes named in -Dcore_native_classes and
# -Dgraphics_native_classes, in that order, and aborts on a name it doesn't know. With a native
# lib and no SIMEE_HOST_ART_FLAGS, this finds the names the lib accepts (one process per name,
# about a minute, kept in <out>/layoutlib-flags) and puts android.graphics.Graphics last, after
# the classes its registration initializes. Environment:
#   SIMEE_HOST_ART_FLAGS      extra runtime flags (-Dkey=value ...), replacing that search
#   SIMEE_HOST_ART_PLAIN_JNI  class prefixes uncritical.py rewrites (default: the ones layoutlib
#                             builds as plain JNI, with Parcel's form found by trying both)
#   SIMEE_HOST_ART_LIBCORE    host (default) or image: the image's ART module jars, no boot image
#   SIMEE_HOST_ART_APK        an APK: also initialize every class of its dex (a release build's
#                             R8 output) in its own class loader, the framework present
#
# Exits 1 when a call fails (each one's line says how).
set -euo pipefail

if [[ $# -lt 4 || $# -gt 5 ]]; then
  sed -n '2,34p' "$0" >&2
  exit 2
fi
# shellcheck source=lib.sh
. "$(dirname "$0")/lib.sh"
hart_setup "$@" || exit
vm() { hart_probe "$@"; }

# Every class of the image's boot jars, in one process.
start=$(date +%s%N)
vm "${jars[@]}" 2>"$out/classes.log" | tee "$out/summary.txt" || echo "class pass exited $?" | tee -a "$out/summary.txt"
echo "process ms=$((($(date +%s%N) - start) / 1000000))" | tee -a "$out/summary.txt"

# A release APK's own classes, with the framework on the boot classpath.
if [[ -n ${SIMEE_HOST_ART_APK:-} ]]; then
  mkdir -p "$out/app"
  echo "app $(basename "$SIMEE_HOST_ART_APK"):" | tee -a "$out/summary.txt"
  probe_dir=$out/app hart_probe --app "$(realpath "$SIMEE_HOST_ART_APK")" 2>"$out/app.log" |
    grep -E '^(classes|failures)' | tee -a "$out/summary.txt" || echo "app pass failed: $out/app.log" | tee -a "$out/summary.txt"
fi

# Each API call in its own process, so a native crash only loses that one.
calls=(uri textutils arraymap bundle log sparsearray rect color systemclock systemproperties looper
  handlerthread parcel bundleparcel matrix path bitmap pixels canvas paint glyphs staticlayout
  motionevent build sqlite json spannable)
works=0
for c in "${calls[@]}"; do
  line=$(vm --calls "$c" 2>>"$out/calls.log" | grep "^call ") || line="call $c CRASHED (calls.log)"
  echo "${line:0:240}" | tee -a "$out/summary.txt"
  [[ $line == "call $c -> "* ]] && works=$((works + 1))
done
echo "$works of ${#calls[@]} calls work" | tee -a "$out/summary.txt"
[[ $works == "${#calls[@]}" ]]
