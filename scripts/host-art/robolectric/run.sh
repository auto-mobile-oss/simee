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
    timeout -s QUIT -k 20 "$limit" "$art/bin/dalvikvm64" -XXlib:libart.so -Xnorelocate -Ximage:"$art/apex/art_boot_images/javalib/boot.art" \
    -Xbootclasspath:"$bcp$d/boot.jar" -Xbootclasspath-locations:"$loc$d/boot.jar" -XjdwpProvider:none -Xss4m -Xmx"${HEAP:-512m}" \
    -Djava.io.tmpdir=/tmp -Duser.home="$HOME" -Drobolectric-deps.properties="$d/deps.properties" \
    -Drobolectric.conscryptMode=OFF "${fl[@]}" \
    -cp "${CP:-$repo/crates/emu-hostart/runner/SimeeRunner.dex:$d/shadow.jar:$d/tests.jar:$d/libs.jar:$d/stubs.jar:$d/res}" "$@"
}
prep() { # prep MODULE
  local d=$T/$1 t0=$SECONDS
  (cd "$repo/ondevice/android" && SIMEE_CP_OUT=$d/cp ./gradlew -q --console=plain --no-configuration-cache -I "$here/cp.gradle" ":$1:simeeCp") >"$O/gradle-cp-$1.log" 2>&1 ||
    { tail -30 "$O/gradle-cp-$1.log"; return 1; }
  say "$1: Gradle class path in $((SECONDS - t0)) s"
  python3 "$here/prep.py" "$d/cp" "$d" "$d8" "$android" "$FW" >"$O/prep-$1.log" 2>&1 || { tail -20 "$O/prep-$1.log"; return 1; }
  # Robolectric's library looks for its own ICU data where ANDROID_I18N_ROOT says.
  cp -n "$d"/res/icu/icudt*.dat "$art/com.android.i18n/etc/icu/"
  grep -E " s$| s, |left out" "$O/prep-$1.log" | tee -a "$O/facts.txt"
}
count() { grep -h '"event":"finished"' "$@" 2>/dev/null | grep -o '"status":"[a-z_]*"' | cut -d'"' -f4 | sort | uniq -c | tr -s ' \n' ' '; }
module() { # module NAME: every class; one whose test aborts the runtime is left behind and the rest go on
  local d=$T/$1 r=$O/art-$1.jsonl t0=$SECONDS n=0 rc
  rm -f "$r"
  cp "$d/classes.txt" "$T/todo.txt"
  while [[ -s $T/todo.txt && $n -lt 12 ]]; do
    n=$((n + 1))
    rm -f "$T/part.jsonl"
    (cd "$repo/ondevice/android/$1" && hart 900 "$d" -Drobolectric.sqliteMode="$SQLITE" -- SimeeRunner --results "$T/part.jsonl" --select-file "$T/todo.txt") >"$O/art-$1.$n.out" 2>&1
    rc=$?
    cat "$T/part.jsonl" >>"$r"
    python3 -I "$here/todo.py" "$T/part.jsonl" "$T/todo.txt" "$r" | tee -a "$O/facts.txt"
  done
  say "$1 on ART: $n runs, last exit $rc, $((SECONDS - t0)) s:$(count "$r")"
}
gradle_run() { # gradle_run NAME: the same classes under Gradle
  local t0=$SECONDS
  (cd "$repo/ondevice/android" && ./gradlew -q --console=plain ":$1:testDebugUnitTest" --rerun --continue) >"$O/gradle-$1.log" 2>&1
  say "$1 under Gradle: exit $? in $((SECONDS - t0)) s"
  python3 -I "$here/compare.py" "$repo/ondevice/android/$1/build/test-results/testDebugUnitTest" "$O/art-$1.jsonl" "$T/$1/classes.txt" >"$O/compare-$1.txt"
  head -60 "$O/compare-$1.txt" | cut -c1-400 | tee -a "$O/facts.txt"
}

oat() { # oat DIR FILTER JAR...: compiles each jar alone, where ART looks for it
  local d=$1 f=$2 j n t0
  shift 2
  for j in "$@"; do
    n=$(basename "$j" .jar) t0=$SECONDS
    mkdir -p "$(dirname "$j")/oat/x86_64"
    ANDROID_DATA=$T/data ANDROID_ROOT=$art ANDROID_ART_ROOT=$art/com.android.art ANDROID_I18N_ROOT=$art/com.android.i18n \
      ANDROID_TZDATA_ROOT=$art/com.android.tzdata LD_LIBRARY_PATH=$art/lib64 timeout 900 "$art/bin/dex2oat64" --instruction-set=x86_64 --android-root="$art" \
      --runtime-arg -Xbootclasspath:"$bcp$d/boot.jar" --runtime-arg -Xbootclasspath-locations:"$loc$d/boot.jar" \
      --boot-image="$art/apex/art_boot_images/javalib/boot.art" --dex-file="$j" --dex-location="$j" \
      --oat-file="$(dirname "$j")/oat/x86_64/$n.odex" "--class-loader-context=PCL[]" --inline-max-code-units=0 --compiler-filter="$f" >"$O/oat-$n.log" 2>&1
    say "dex2oat $f $n: exit $? in $((SECONDS - t0)) s, $(du -m "$(dirname "$j")/oat/x86_64/$n.odex" 2>/dev/null | cut -f1) MB"
  done
}

pick_heap() { # a region space takes twice the heap, in one piece below the boot image at 0x70000000
  for h in 736m 512m; do
    HEAP=$h
    CP=$1/shadow.jar hart 60 "$1" -- simee.Rt >"$O/heap-$h.out" 2>&1
    grep -q "Check failed" "$O/heap-$h.out" || break
  done
  say "heap: $HEAP"
}

say "$(nproc) CPUs: $(lscpu | sed -n 's/^Model name: *//p')"
m=$1
prep "$m" || exit 1
pick_heap "$T/$m"
# The probe runs in one loader, so the SDK's jar joins its class path.
sdk=$(sed -n 's/.*=\(.*android-all-instrumented-11-.*\)/\1/p' "$T/$m/deps.properties")
CP=$T/$m/shadow.jar:$sdk:$T/$m/libs.jar:$T/$m/res TAGS='*:w' hart 120 "$T/$m" -- RoboProbe >"$O/probe.out" 2>&1
say "probe: exit $?"
grep PROBE "$O/probe.out" | tee -a "$O/facts.txt"
head -c 7000 "$O/probe.out"
# If the first form aborts the runtime, the second says whether native SQLite is why.
for v in NATIVE LEGACY; do
  (cd "$repo/ondevice/android/$m" && TAGS='*:w' hart 300 "$T/$m" -Drobolectric.logging=stderr -Drobolectric.sqliteMode=$v -- SimeeRunner --results "$O/smoke-$v.jsonl" --select SmokeTest) >"$O/smoke-$v.out" 2>&1
  say "smoke, SQLite $v: exit $?:$(count "$O/smoke-$v.jsonl")"
  grep -q '"status":"ok"' "$O/smoke-$v.jsonl" && break
done
grep -q '"status":"ok"' "$O/smoke-$v.jsonl" || exit 0
SQLITE=$v
if [[ $m == auto-mobile-sdk ]]; then
  (cd "$repo/ondevice/android/$m" && hart 300 "$T/$m" -- Run dev.jasonpearson.automobile.sdk.FrameMetricsCollectorTest dev.jasonpearson.automobile.sdk.AutoMobileSDKFirstActivityTapTrackingTest) >"$O/diag.out" 2>&1
fi
for m in $m "${@:2}"; do
  [[ $m == "$1" ]] || prep "$m" || continue
  module "$m"
  gradle_run "$m"
done
# The same classes three times each way, in turn: host ART, Gradle with a warm daemon, and the JVM alone.
[[ $1 != control-proxy ]] || exit 0
m=$1 d=$T/$1 G=$repo/ondevice/android
export -f hart
export repo T here bcp loc art HEAP
for i in 1 2 3; do
  cd "$G/$m" || exit 1
  python3 -I "$here/first.py" "$m ART $i" "$O/facts.txt" "$T/t.jsonl" '"finished"' -- bash -c "hart 900 $d -Drobolectric.sqliteMode=$SQLITE -- SimeeRunner --results $T/t.jsonl --select-file $d/classes.txt"
  python3 -I "$here/first.py" "$m ART, one class, $i" "$O/facts.txt" "$T/t.jsonl" '"finished"' -- bash -c "hart 900 $d -- SimeeRunner --results $T/t.jsonl --select SmokeTest"
  CP=$d/c-probe:$(paste -sd: "$d/cp/cp.txt")
  python3 -I "$here/first.py" "$m JVM $i" "$O/facts.txt" - 'FINISHED' -- java -cp "$CP" -Drobolectric-deps.properties="$d/cp/deps.txt" Run $(cat "$d/classes.txt")
  python3 -I "$here/first.py" "$m JVM, one class, $i" "$O/facts.txt" - 'FINISHED' -- java -cp "$CP" -Drobolectric-deps.properties="$d/cp/deps.txt" Run SmokeTest
  unset CP
  cd "$G" || exit 1
  python3 -I "$here/first.py" "$m Gradle $i" "$O/facts.txt" - 'nothing' -- ./gradlew -q --console=plain ":$m:testDebugUnitTest" --rerun
  python3 -I "$here/gradle-first.py" "$G/$m/build/test-results/testDebugUnitTest" | tee -a "$O/facts.txt"
done
# The same again with every dex compiled ahead of time.
[[ $m == auto-mobile-sdk ]] || exit 0
oat "$d" speed "$d/libs.jar" "$d/tests.jar" "$d/shadow.jar" $(cut -d= -f2 "$d/deps.properties")
cd "$G/$m" || exit 1
for i in 1 2 3; do
  python3 -I "$here/first.py" "$m ART compiled $i" "$O/facts.txt" "$T/aot.jsonl" '"finished"' -- bash -c "hart 900 $d -Dsimee.oat=true -Drobolectric.sqliteMode=$SQLITE -- SimeeRunner --results $T/aot.jsonl --select-file $d/classes.txt"
  say "  $(count "$T/aot.jsonl")"
  python3 -I "$here/first.py" "$m ART compiled, one class, $i" "$O/facts.txt" "$T/t.jsonl" '"finished"' -- bash -c "hart 900 $d -Dsimee.oat=true -- SimeeRunner --results $T/t.jsonl --select SmokeTest"
done
cp "$T/aot.jsonl" "$O/aot-$m.jsonl"
TAGS='*:w' hart 300 "$d" -Dsimee.oat=true -verbose:oat -- SimeeRunner --results "$T/t.jsonl" --select SmokeTest >"$O/oat-smoke.out" 2>&1
