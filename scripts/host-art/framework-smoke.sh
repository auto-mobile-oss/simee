#!/usr/bin/env bash
# Boots an Android system image's framework jars on a prebuilt host ART (no device, no KVM) and
# reports which classes initialize, which natives are missing, and which API calls work.
#
#   scripts/host-art/framework-smoke.sh <host-art-dir> <framework-dir> <android.jar> <out> [native-lib]
#
# <host-art-dir>   an unpacked host ART (docs/research/host-art.md section 2); its path must
#                  contain /host/.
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
#   SIMEE_HOST_ART_PLAIN_JNI  class prefixes uncritical.py rewrites (default: the graphics list)
#   SIMEE_HOST_ART_LIBCORE    host (default) or image: the image's ART module jars, no boot image
#   SIMEE_HOST_ART_APK        an APK: also initialize every class of its dex (a release build's
#                             R8 output) in its own class loader, the framework present
set -euo pipefail

if [[ $# -lt 4 || $# -gt 5 ]]; then
  sed -n '2,31p' "$0" >&2
  exit 2
fi
art=$(realpath "$1")
fw=$(realpath "$2")
android_jar=$(realpath "$3")
out=$(realpath -m "$4")
native=${5:+$(realpath "$5")}
here=$(cd "$(dirname "$0")" && pwd)

[[ $art == */host/* ]] || {
  echo "$art: host ART refuses to run unless its path contains /host/" >&2
  exit 2
}
mkdir -p "$out/classes" "$out/data"

# The probe: javac against the API jar, d8 to dex.
javac -q --release 17 -nowarn -cp "$android_jar" -d "$out/classes" "$here/FrameworkProbe.java" 2>/dev/null ||
  javac --release 17 -nowarn -cp "$android_jar" -d "$out/classes" "$here/FrameworkProbe.java"
java -cp "$art/framework/d8.jar" com.android.tools.r8.D8 --min-api 35 --lib "$android_jar" \
  --output "$out/probe.jar" "$out"/classes/*.class

# Host ART's boot jars as files and as the locations its boot image recorded. With
# SIMEE_HOST_ART_LIBCORE=image, the image's own ART module jars (core-oj, core-libart, okhttp,
# bouncycastle, apache-xml) replace the host's: the framework then sees the libcore it was built
# against, and the runtime runs without its boot image.
image_libcore=${SIMEE_HOST_ART_LIBCORE:-host}
host_bcp="" host_loc="" sep=""
for m in core-oj core-libart okhttp bouncycastle apache-xml core-icu4j conscrypt; do
  case $m in
    conscrypt) apex=com.android.conscrypt ;;
    core-icu4j) apex=com.android.i18n ;;
    *) apex=com.android.art ;;
  esac
  if [[ $image_libcore == image && $apex == com.android.art ]]; then
    host_bcp+="$sep$fw/apex/$apex/javalib/$m.jar"
    host_loc+="$sep$fw/apex/$apex/javalib/$m.jar"
  else
    host_bcp+="$sep$art/apex/$apex/javalib/$m.jar"
    host_loc+="${sep}out/host/linux-x86/apex/$apex/javalib/$m.jar"
  fi
  sep=:
done
image=(-Ximage:"$art/apex/art_boot_images/javalib/boot.art")
[[ $image_libcore == image ]] && image=(-Xnoimage-dex2oat)

# The image's boot jars, less those the host ART brings: device paths and host files.
paths=() jars=()
while read -r p; do
  case $p in
    /apex/com.android.art/* | */core-icu4j.jar | */conscrypt.jar) continue ;;
    /apex/*) f=$fw/apex/${p#/apex/} ;;
    *) f=$fw$p ;;
  esac
  paths+=("$p")
  jars+=("$f")
done <"$fw/bootclasspath.txt"

# run <jar>... -- <runtime flag>... -- <probe arg>...: the probe on host ART, those jars last
# on the boot classpath.
run() {
  local bcp=$host_bcp loc=$host_loc rt=()
  while [[ $1 != -- ]]; do
    bcp+=":$1" loc+=":$1"
    shift
  done
  shift
  while [[ $1 != -- ]]; do
    rt+=("$1")
    shift
  done
  shift
  ANDROID_DATA=$out/data ANDROID_ROOT=$art ANDROID_ART_ROOT=$art/com.android.art \
    ANDROID_I18N_ROOT=$art/com.android.i18n ANDROID_TZDATA_ROOT=$art/com.android.tzdata \
    ANDROID_LOG_TAGS=${ANDROID_LOG_TAGS:-*:f} LD_LIBRARY_PATH=$art/lib64 \
    timeout 300 "$art/bin/dalvikvm64" -XXlib:libart.so -Xnorelocate "${image[@]}" \
    -Xbootclasspath:"$bcp" -Xbootclasspath-locations:"$loc" -XjdwpProvider:none \
    "${rt[@]}" -cp "$out/probe.jar" FrameworkProbe "${probe_dir:-$out}" "$@"
}

# layoutlib's data directory: the lib is <data>/linux/lib64/libandroid_runtime.so.
if [[ -n $native && -z ${SIMEE_HOST_ART_FLAGS:-} ]]; then
  data=$(cd "$(dirname "$native")/../.." && pwd)
  icu=$(echo "$data"/icu/icudt*.dat)
  base=(-Dicu.data.path="$icu" -Dkeyboard_paths="$data/keyboards/Generic.kcm")
  if [[ ! -s $out/layoutlib-flags ]]; then
    core=() gfx=()
    for c in $(strings "$native" | grep -E '^android\.[a-z]+(\.[a-z]+)*\.[A-Z][A-Za-z$]*$' | sort -u); do
      [[ $c == android.graphics.Graphics ]] && continue
      if run "${jars[@]}" -- "${base[@]}" -Dcore_native_classes="$c" -Dgraphics_native_classes= -- \
        --load "$native" --calls rect >/dev/null 2>&1; then
        core+=("$c")
      elif run "${jars[@]}" -- "${base[@]}" -Dcore_native_classes= -Dgraphics_native_classes="$c" -- \
        --load "$native" --calls rect >/dev/null 2>&1; then
        gfx+=("$c")
      fi
    done
    gfx+=(android.graphics.Graphics)
    (
      IFS=,
      echo "${base[*]/#/} -Dcore_native_classes=${core[*]} -Dgraphics_native_classes=${gfx[*]}"
    ) | sed 's/,-D/ -D/' >"$out/layoutlib-flags"
  fi
  SIMEE_HOST_ART_FLAGS=$(cat "$out/layoutlib-flags")
  echo "layoutlib flags: $out/layoutlib-flags"
fi
read -ra flags <<<"${SIMEE_HOST_ART_FLAGS:-}"

# The classes whose natives the native runtime registers as plain JNI though the image marks
# them @CriticalNative: layoutlib's graphics classes (uncritical.py says why).
plain=${SIMEE_HOST_ART_PLAIN_JNI:-$(grep -o 'graphics_native_classes=[^ ]*' <<<"${SIMEE_HOST_ART_FLAGS:-}" | cut -d= -f2 || true)}
if [[ -n $native && -n $plain ]]; then
  mkdir -p "$out/jars"
  for i in "${!jars[@]}"; do
    g=$out/jars/$(echo "${paths[$i]#/}" | tr / _)
    python3 -I "$here/uncritical.py" "${jars[$i]}" "$g" "$plain" >/dev/null
    jars[i]=$g
  done
fi

load=()
# With a native runtime, SystemProperties works: give it the image's build.prop.
[[ -n $native ]] && load=(--load "$native" --props "$fw/system/build.prop")
vm() {
  run "${jars[@]}" -- "${flags[@]}" -- "${load[@]}" "$@"
}

# Every class of the image's boot jars, in one process.
start=$(date +%s%N)
vm "${jars[@]}" 2>"$out/classes.log" | tee "$out/summary.txt" || echo "class pass exited $?" | tee -a "$out/summary.txt"
echo "process ms=$((($(date +%s%N) - start) / 1000000))" | tee -a "$out/summary.txt"

# A release APK's own classes, with the framework on the boot classpath.
if [[ -n ${SIMEE_HOST_ART_APK:-} ]]; then
  mkdir -p "$out/app"
  echo "app $(basename "$SIMEE_HOST_ART_APK"):" | tee -a "$out/summary.txt"
  probe_dir=$out/app run "${jars[@]}" -- "${flags[@]}" -- "${load[@]}" --app "$(realpath "$SIMEE_HOST_ART_APK")" 2>"$out/app.log" |
    grep -E '^(classes|failures)' | tee -a "$out/summary.txt" || echo "app pass failed: $out/app.log" | tee -a "$out/summary.txt"
fi

# Each API call in its own process, so a native crash only loses that one.
calls=(uri textutils arraymap bundle log sparsearray rect color systemclock systemproperties looper
  parcel matrix path bitmap canvas paint sqlite json spannable)
for c in "${calls[@]}"; do
  line=$(vm --calls "$c" 2>>"$out/calls.log" | grep "^call ") || line="call $c CRASHED (calls.log)"
  echo "${line:0:240}" | tee -a "$out/summary.txt"
done
