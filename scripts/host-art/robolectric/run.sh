#!/usr/bin/env bash
# Throwaway: Robolectric tests on plain host ART. run.sh STAGE OUT [module...]
set -uo pipefail
stage=$1 O=$2
shift 2
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../../.." && pwd)
mkdir -p "$O"
O=$(realpath "$O")
T=${RUNNER_TEMP:-/tmp}/robo
FW=$HOME/.cache/simee/robo-fw
mkdir -p "$T" "$FW"
. "$repo/scripts/host-art/lib.sh"
hart_fetch || exit 1
art=$HART_ART
android=$ANDROID_HOME/platforms/android-35/android.jar
d8=$(ls -d "$ANDROID_HOME"/build-tools/3[67]*/lib/d8.jar | sort -V | tail -1)
say() { echo "$*" | tee -a "$O/facts.txt"; }

bcp="" loc=""
for m in com.android.art/javalib/{core-oj,core-libart,okhttp,bouncycastle,apache-xml} com.android.i18n/javalib/core-icu4j com.android.conscrypt/javalib/conscrypt; do
  bcp+=$art/apex/$m.jar: loc+=out/host/linux-x86/apex/$m.jar:
done
hart() { # hart LIMIT DIR JVMFLAGS... -- MAIN ARGS...
  local limit=$1 d=$2 fl=()
  shift 2
  while [[ $1 != -- ]]; do fl+=("$1"); shift; done
  shift
  mkdir -p "$T/data"
  ANDROID_DATA=$T/data ANDROID_ROOT=$art ANDROID_ART_ROOT=$art/com.android.art ANDROID_I18N_ROOT=$art/com.android.i18n \
    ANDROID_TZDATA_ROOT=$art/com.android.tzdata ANDROID_LOG_TAGS=${TAGS:-*:e} LD_LIBRARY_PATH=$art/lib64 \
    timeout "$limit" "$art/bin/dalvikvm64" -XXlib:libart.so -Xnorelocate -Ximage:"$art/apex/art_boot_images/javalib/boot.art" \
    -Xbootclasspath:"$bcp$d/boot.jar" -Xbootclasspath-locations:"$loc$d/boot.jar" -XjdwpProvider:none -Xmx3g \
    -Djava.io.tmpdir=/tmp -Duser.home="$HOME" -Drobolectric-deps.properties="$d/deps.properties" "${fl[@]}" \
    -cp "${CP:-$repo/crates/emu-hostart/runner/SimeeRunner.dex:$d/shadow.jar:$d/tests.jar:$d/libs.jar:$d/stubs.jar:$d/res}" "$@"
}
prep() { # prep MODULE
  local d=$T/$1 t0=$SECONDS
  (cd "$repo/ondevice/android" && SIMEE_CP_OUT=$d/cp ./gradlew -q --console=plain --no-configuration-cache -I "$here/cp.gradle" ":$1:simeeCp") >"$O/gradle-cp-$1.log" 2>&1 ||
    { tail -30 "$O/gradle-cp-$1.log"; return 1; }
  say "$1: Gradle class path in $((SECONDS - t0)) s"
  python3 "$here/prep.py" "$d/cp" "$d" "$d8" "$android" "$FW" >"$O/prep-$1.log" 2>&1 || { tail -20 "$O/prep-$1.log"; return 1; }
  grep -E " s$| s, |left out" "$O/prep-$1.log" | tee -a "$O/facts.txt"
}
count() { grep -h '"event":"finished"' "$@" 2>/dev/null | grep -o '"status":"[a-z_]*"' | cut -d'"' -f4 | sort | uniq -c | tr -s ' \n' ' '; }
module() { # module NAME [select-file]
  local d=$T/$1 r=$O/art-$1.jsonl t0=$SECONDS
  rm -f "$r"
  (cd "$repo/ondevice/android/$1" && hart 1500 "$d" -- SimeeRunner --results "$r" --select-file "${2:-$d/classes.txt}") >"$O/art-$1.out" 2>&1
  say "$1 on ART: exit $? in $((SECONDS - t0)) s:$(count "$r")"
}
gradle_run() { # gradle_run NAME: the same classes under Gradle
  local t0=$SECONDS
  (cd "$repo/ondevice/android" && ./gradlew -q --console=plain ":$1:testDebugUnitTest" --rerun --continue) >"$O/gradle-$1.log" 2>&1
  say "$1 under Gradle: exit $? in $((SECONDS - t0)) s"
  python3 -I "$here/compare.py" "$repo/ondevice/android/$1/build/test-results/testDebugUnitTest" "$O/art-$1.jsonl" "$T/$1/classes.txt" >"$O/compare-$1.txt"
  head -60 "$O/compare-$1.txt" | cut -c1-400 | tee -a "$O/facts.txt"
}

say "$(nproc) CPUs: $(lscpu | sed -n 's/^Model name: *//p')"
case $stage in
  first)
    prep "$1" || exit 1
    # The probe runs in one loader, so the SDK's jar joins its class path.
    fw=$(sed -n 's/.*11-robolectric.*=//p' "$T/$1/deps.properties")
    CP=$T/$1/shadow.jar:$fw:$T/$1/libs.jar:$T/$1/res TAGS='*:w' hart 120 "$T/$1" -- RoboProbe >"$O/probe.out" 2>&1
    say "probe: exit $?"
    grep PROBE "$O/probe.out" | tee -a "$O/facts.txt"
    head -c 6000 "$O/probe.out"
    rm -f "$O/smoke.jsonl"
    TAGS='*:w' hart 300 "$T/$1" -Drobolectric.logging=stderr -- SimeeRunner --results "$O/smoke.jsonl" --select SmokeTest >"$O/smoke.out" 2>&1
    say "smoke: exit $?:$(count "$O/smoke.jsonl")"
    head -c 9000 "$O/smoke.out"
    cut -c1-6000 "$O/smoke.jsonl"
    module "$1"
    gradle_run "$1"
    ;;
esac
