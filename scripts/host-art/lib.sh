# shellcheck shell=bash disable=SC2034
# (SC2034: the HART_* variables are read by the scripts that source it.)
# Host ART with a system image's framework on its boot classpath: what framework-smoke.sh and
# scripts/bench/host-art-tests.sh share; sourced, never run.
#
#   hart_setup <host-art-dir> <framework-dir> <android.jar> <out> [native-lib]
#   hart_java <classpath> <main class> [args...]    # one process: the framework, the native lib
#   hart_main <classpath> <main class> [args...]    # the same, after the lib and properties
#   hart_probe [probe args...]                      # FrameworkProbe <out> --load ... --props ...
#   hart_fetch [cache dir]                          # the pinned host ART, layoutlib, android-all
#   hart_fetch_layoutlib16 [cache dir]              # layoutlib 16 for this host: simee's own ART's pair
#
# hart_setup builds FrameworkProbe, lays out the boot classpath (host ART's libcore first, the
# image's other boot jars after, in the image's order) and, with a native lib, finds the class
# lists layoutlib's JNI_OnLoad accepts and rewrites @CriticalNative where its natives need it.
# framework-smoke.sh's header lists the environment it reads.

# What GNU coreutils has and a Mac doesn't, by its own names there.
hart_timeout() { # SECONDS COMMAND...: the command, killed after that long
  if command -v timeout >/dev/null; then
    timeout "$@"
  else # perl's alarm outlives exec, and its signal ends the program
    perl -e 'alarm shift; exec { $ARGV[0] } @ARGV or die "$ARGV[0]: $!\n"' "$@"
  fi
}
hart_sha1() { # FILE
  if command -v sha1sum >/dev/null; then sha1sum "$1"; else shasum -a 1 "$1"; fi | cut -d' ' -f1
}

hart_setup() {
  art=$(realpath "$1")
  fw=$(realpath "$2")
  android_jar=$(realpath "$3")
  mkdir -p "$4"
  out=$(realpath "$4")
  native=${5:+$(realpath "$5")}
  here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
  # A host ART auto-mobile-oss/host-art's build/build.sh made: its own boot jar, no boot image, no /host/ rule.
  own=0
  [[ -x $art/bin/dalvikvm && -f $art/framework/core-all.jar ]] && own=1
  [[ $own == 1 || $art == */host/* ]] || {
    echo "$art: host ART refuses to run unless its path contains /host/" >&2
    return 2
  }
  mkdir -p "$out/classes" "$out/data"

  # The probe: javac against the API jar, d8 to dex.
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
  [[ $image_libcore == image || $own == 1 ]] && image=(-Xnoimage-dex2oat)
  if [[ $own == 1 ]]; then
    # core-all.jar holds all of the seven above.
    host_bcp=$art/framework/core-all.jar
    host_loc=$host_bcp
  fi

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

  # layoutlib's data directory: the lib is <data>/linux/lib64/libandroid_runtime.so.
  if [[ -n $native && -z ${SIMEE_HOST_ART_FLAGS:-} ]]; then
    data=$(cd "$(dirname "$native")/../.." && pwd)
    icu=$(echo "$data"/icu/icudt*.dat)
    base=(-Dicu.data.path="$icu" -Dkeyboard_paths="$data/keyboards/Generic.kcm")
    if [[ ! -s $out/layoutlib-flags ]]; then
      core=() gfx=() later=()
      accepts() { # accepts CORE GRAPHICS: whether JNI_OnLoad takes those lists
        hart_exec "${jars[@]}" -- "${base[@]}" -Dcore_native_classes="$1" -Dgraphics_native_classes="$2" -- \
          "$out/probe.jar" FrameworkProbe "$out" --load "$native" --calls rect >/dev/null 2>&1
      }
      # Candidates: the lib's dotted class names, and its JNI names (android/util/Log), since some
      # registered classes (Log, SystemClock, Parcel) appear only in that form.
      for c in $(strings "$native" | grep -E '^android([./][a-z]+)+[./][A-Z][A-Za-z$]*$' | tr / . | sort -u); do
        [[ $c == android.graphics.Graphics ]] && continue
        if accepts "$c" ""; then
          core+=("$c")
        elif accepts "" "$c"; then
          gfx+=("$c")
        else
          later+=("$c")
        fi
      done
      # A name that fails alone may only need others registered first (Binder's initializer logs:
      # Log's natives): retry each at the end of the accepted core list.
      for c in ${later[@]+"${later[@]}"}; do
        if accepts "$(
          IFS=,
          echo "${core[*]},$c"
        )" ""; then core+=("$c"); fi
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
  # them @CriticalNative (uncritical.py says why): in layoutlib 15.0.1 and 16.0.1 alike, those that
  # draw and these four. Parcel's are plain in 16.0.1 and not in 15.0.1: hart_parcel_form tries.
  image_jars=("${jars[@]}")
  natives="" own_natives=""
  if [[ -n $native ]]; then
    local lists=",${SIMEE_HOST_ART_FLAGS//[= ]/,},"
    hart_natives "$lists"
    plain=${SIMEE_HOST_ART_PLAIN_JNI:-}
    if [[ -z $plain ]]; then
      plain='android.graphics.*,android.content.res.ApkAssets,android.content.res.XmlBlock,android.os.SystemProperties,android.view.MotionEvent'
      plain+=${own_natives:+,$own_natives}
      if [[ $lists == *,android.os.Parcel,* ]]; then
        [[ -s $out/parcel-form ]] || hart_parcel_form >"$out/parcel-form"
        echo "Parcel's natives: $(cat "$out/parcel-form")"
        [[ $(cat "$out/parcel-form") == plain* ]] && plain+=,android.os.Parcel
      fi
    fi
    hart_rewrite "$plain"
  fi

  load=()
  # With a native runtime, SystemProperties works: give it the image's build.prop, while the lib
  # loads (FrameworkProbe's Seed says why).
  if [[ -n $native ]]; then load=(--props "$fw/system/build.prop" --load "$native"); fi
  if [[ -n $natives ]]; then load+=(--load "$natives"); fi
  local res=$fw/system/framework/framework-res.apk
  if [[ -n $native && -e $res ]]; then load+=(--framework-res "$res"); fi
  # And layoutlib's fonts as the system fonts, so text measures and draws (#4519).
  local fonts
  [[ -n $native ]] && fonts=$(cd "$(dirname "$native")/../.." && pwd)/fonts
  if [[ -n $native && -f $fonts/font_fallback.xml ]]; then load+=(--fonts "$fonts"); fi
}

# simee's own natives, from its fork of Android's sources, at the release `host_test` pins.
HART_NATIVES_URL=https://raw.githubusercontent.com/auto-mobile-oss/host-art/art-16.0.0_r4-1/natives/natives.cpp
HART_NATIVES_SHA1=876aa6eb87348ca8cc40cbac02386368de05362d

# hart_natives <class lists>: builds simee's own natives (natives.cpp above) for the classes of
# theirs the native lib's accepted lists lack; sets natives to the library, own_natives to the
# classes, and adds the flag that names them. Needs a C++ compiler and, the first
# time, the network; without them those natives stay missing.
hart_natives() {
  local c missing="" src=${XDG_CACHE_HOME:-$HOME/.cache}/simee/host-art/natives-$HART_NATIVES_SHA1.cpp lib=$out/libsimee_natives.so java_home
  # shellcheck disable=SC2016 # a class's name, not an expansion
  for c in android.os.Binder android.os.MessageQueue android.os.Parcel \
    'android.os.PerfettoTrace$Category' android.os.PerfettoTrackEventExtra android.os.Process android.os.Trace; do
    [[ $1 == *,$c,* ]] || missing+=${missing:+,}$c
  done
  [[ -n $missing ]] || return 0
  mkdir -p "$(dirname "$src")"
  hart_fetch_one "$HART_NATIVES_URL" "$HART_NATIVES_SHA1" "$src" || {
    echo "no natives for $missing: natives.cpp couldn't be fetched" >&2
    return 0
  }
  if [[ ! $lib -nt $src ]]; then
    java_home=$(java -XshowSettings:properties -version 2>&1 | sed -n 's/^ *java\.home = //p')
    if ! "${CXX:-c++}" -std=c++17 -O1 -Wall -Wextra -Wno-write-strings -shared -fPIC -I"$java_home/include" \
      -I"$java_home/include/darwin" -I"$java_home/include/linux" -o "$lib" "$src"; then
      rm -f "$lib"
      echo "no natives for $missing: natives.cpp didn't build" >&2
      return 0
    fi
  fi
  natives=$lib own_natives=$missing
  flags+=(-Dsimee_native_classes="$missing")
  echo "simee's natives for: $missing"
}

# hart_rewrite <classes>: sets jars to the image's with those classes' natives called as plain JNI,
# rewritten once per list: a rewrite every run would evict them from the page cache.
hart_rewrite() {
  local fresh=0 i g
  mkdir -p "$out/jars"
  [[ $(cat "$out/jars/.plain" 2>/dev/null) == "$1" ]] && fresh=1
  [[ $fresh == 1 ]] || rm -f "$out/jars/.plain"
  for i in "${!image_jars[@]}"; do
    g=$out/jars/$(echo "${paths[$i]#/}" | tr / _)
    [[ $fresh == 1 && -s $g ]] || python3 -I "$here/uncritical.py" "${image_jars[$i]}" "$g" "$1" >/dev/null
    jars[i]=$g
  done
  echo "$1" >"$out/jars/.plain"
}

# hart_parcel_form: prints how the native lib's Parcel natives want to be called, by writing an int
# and reading it back each way in a process of its own (called the wrong way, they read 0 or
# crash): "critical", as the image marks them, or "plain".
hart_parcel_form() {
  local form got
  for form in critical plain; do
    hart_rewrite "$plain$([[ $form == plain ]] && echo ,android.os.Parcel)"
    got=$(hart_java "$out/probe.jar" FrameworkProbe "$out" --load "$native" --calls parcel 2>/dev/null) || true
    if grep -q '^call parcel -> 42$' <<<"$got"; then
      echo "$form"
      return
    fi
  done
  echo "critical (a guess: an int written reads back neither way)"
}

# hart_exec <jar>... -- <runtime flag>... -- <classpath> <main> [arg...]: one host ART process,
# those jars last on the boot classpath.
hart_exec() {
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
  if [[ $own == 1 ]]; then
    ANDROID_DATA=$out/data ANDROID_ROOT=$art/root/system ANDROID_ART_ROOT=$art/root/art \
      ANDROID_I18N_ROOT=$art/root/i18n ANDROID_TZDATA_ROOT=$art/root/tzdata \
      ANDROID_LOG_TAGS=${ANDROID_LOG_TAGS:-*:f} hart_timeout 300 "$art/bin/dalvikvm" "${image[@]}" \
      -Xbootclasspath:"$bcp" -Xbootclasspath-locations:"$loc" -XjdwpProvider:none \
      ${rt[@]+"${rt[@]}"} -cp "$@"
    return
  fi
  ANDROID_DATA=$out/data ANDROID_ROOT=$art ANDROID_ART_ROOT=$art/com.android.art \
    ANDROID_I18N_ROOT=$art/com.android.i18n ANDROID_TZDATA_ROOT=$art/com.android.tzdata \
    ANDROID_LOG_TAGS=${ANDROID_LOG_TAGS:-*:f} LD_LIBRARY_PATH=$art/lib64${HART_JNI:+:$HART_JNI} \
    hart_timeout 300 "$art/bin/dalvikvm64" -XXlib:libart.so -Xnorelocate "${image[@]}" \
    -Xbootclasspath:"$bcp" -Xbootclasspath-locations:"$loc" -XjdwpProvider:none \
    ${rt[@]+"${rt[@]}"} -cp "$@"
}

# hart_java <classpath> <main> [arg...]: a program with the framework and its native runtime.
hart_java() {
  hart_exec "${jars[@]}" -- ${flags[@]+"${flags[@]}"} -- "$@"
}

# hart_main <classpath> <main> [arg...]: a program on the framework as an app process would see
# it: FrameworkProbe launches it after loading the native lib and setting the properties.
hart_main() {
  local cp=$1
  shift
  hart_java "$out/probe.jar:$cp" FrameworkProbe "$out" ${load[@]+"${load[@]}"} --main "$@"
}

# hart_probe [arg...]: FrameworkProbe into $probe_dir (default <out>), the native lib loaded and
# the image's build.prop set as properties.
hart_probe() {
  hart_java "$out/probe.jar" FrameworkProbe "${probe_dir:-$out}" ${load[@]+"${load[@]}"} "$@"
}

# The pinned runtime pieces for the matched Android 15 set (docs/research/host-art.md section 9):
# R8's host ART 15, layoutlib-runtime 15.0.1 for Linux, Robolectric's android-all 15 (only to
# compile against; the SDK's platforms/android-35/android.jar does as well). Each is checked by
# sha1 before it is unpacked.
HART_ART_URL=https://storage.googleapis.com/r8-deps/b793914b82da4e1b94ec14750788981063b8c57f
HART_ART_SHA1=b793914b82da4e1b94ec14750788981063b8c57f
HART_LAYOUTLIB_URL=https://maven.google.com/com/android/tools/layoutlib/layoutlib-runtime/15.0.1/layoutlib-runtime-15.0.1-linux.jar
HART_LAYOUTLIB_SHA1=d0c4f568cc5ce179c080c7aafb7d9a82a74db708
HART_ANDROID_ALL_URL=https://repo1.maven.org/maven2/org/robolectric/android-all/15-robolectric-12650502/android-all-15-robolectric-12650502.jar
HART_ANDROID_ALL_SHA1=d58d66c41a3ca3acd2043811cea1910bb2c4149a

# hart_fetch [cache dir]: downloads and unpacks what is missing, then sets HART_ART (the host ART
# directory; its path contains /host/ as the runtime requires), HART_NATIVE (layoutlib's
# libandroid_runtime.so) and HART_ANDROID_ALL (a jar to compile against). About 1.2 GB the first time.
hart_fetch_one() { # URL SHA1 FILE
  [[ -s $3 ]] && return 0
  curl -fsSL --retry 3 -o "$3.part" "$1" || return 1
  [[ $(hart_sha1 "$3.part") == "$2" ]] || {
    echo "$1: sha1 mismatch" >&2
    rm -f "$3.part"
    return 1
  }
  mv "$3.part" "$3"
}

# hart_fetch_layoutlib16 [dir]: sets HART_NATIVE to layoutlib 16.0.1's native runtime for this host,
# which goes with an API 36 image and simee's own host ART.
hart_fetch_layoutlib16() {
  local dir=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/host-art} f os sha lib
  case $(uname -s)-$(uname -m) in
    Linux-x86_64) os=linux sha=35f5438a5883c7de8dc9382bfb29c47d876c72bb lib=linux/lib64/libandroid_runtime.so ;;
    Darwin-arm64) os=mac-arm sha=d0be1f8e060e34951f832516b561bc22f146c15d lib=mac-arm/lib64/libandroid_runtime.dylib ;;
    *)
      echo "layoutlib has no native runtime for $(uname -s) $(uname -m)" >&2
      return 1
      ;;
  esac
  HART_NATIVE=$dir/layoutlib-16.0.1/data/$lib
  [[ -s $HART_NATIVE ]] && return 0
  f=$dir/layoutlib-runtime-16.0.1-$os.jar
  mkdir -p "$dir/layoutlib-16.0.1"
  hart_fetch_one "https://maven.google.com/com/android/tools/layoutlib/layoutlib-runtime/16.0.1/layoutlib-runtime-16.0.1-$os.jar" "$sha" "$f" || return 1
  unzip -q -o "$f" 'data/*' -d "$dir/layoutlib-16.0.1" && rm -f "$f"
}

hart_fetch() {
  local dir=${1:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/host-art} f
  mkdir -p "$dir"
  f=$dir/art-15.0.0-beta2.tar.gz
  if [[ ! -x $dir/host/art-15.0.0-beta2/bin/dalvikvm64 ]]; then
    hart_fetch_one "$HART_ART_URL" "$HART_ART_SHA1" "$f" || return 1
    mkdir -p "$dir/host" && tar xzf "$f" -C "$dir/host" && rm -f "$f"
  fi
  f=$dir/layoutlib-runtime-15.0.1-linux.jar
  if [[ ! -s $dir/layoutlib-15.0.1/data/linux/lib64/libandroid_runtime.so ]]; then
    hart_fetch_one "$HART_LAYOUTLIB_URL" "$HART_LAYOUTLIB_SHA1" "$f" || return 1
    mkdir -p "$dir/layoutlib-15.0.1" && unzip -q -o "$f" 'data/*' -d "$dir/layoutlib-15.0.1" && rm -f "$f"
  fi
  hart_fetch_one "$HART_ANDROID_ALL_URL" "$HART_ANDROID_ALL_SHA1" "$dir/android-all-15.jar" || return 1
  HART_ART=$dir/host/art-15.0.0-beta2
  HART_NATIVE=$dir/layoutlib-15.0.1/data/linux/lib64/libandroid_runtime.so
  HART_ANDROID_ALL=$dir/android-all-15.jar
}
