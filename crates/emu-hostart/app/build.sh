#!/usr/bin/env bash
# Builds HostApp.dex from src/*.kt, the checked-in dex host_app runs an APK's activity with
# (crates/emu-hostart/src/app.rs): kotlinc against the framework of Android 16, then R8, which leaves out the parts of
# the Kotlin library nothing uses. The same dex runs on Android 15 and 16. fixture/*.kt, the app host_app's end to end
# test runs, becomes fixture/Broadcasts.dex the same way. Needs a JDK 17 or newer and curl; the pinned
# jars (about 300 MB, the framework most of it) are fetched into the cache pinned.sh names and checked by SHA-256.
#
#   crates/emu-hostart/app/build.sh           # rewrites the two dex files and HostApp.sha256
#   crates/emu-hostart/app/build.sh --check   # fails when either is stale (rebuilds into a temp dir)
#
# A change to a source needs this run: a test in emu-hostart fails while the recorded SHA-256 of the sources differs
# from theirs.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=../pinned.sh
source "$here/../pinned.sh"
check=0
[[ ${1:-} == --check ]] && check=1

maven=https://repo1.maven.org/maven2
kotlin=2.4.21
framework=android-all-instrumented-16-robolectric-13921718-i7.jar
compiler=(
  "kotlin-compiler-embeddable-$kotlin.jar $maven/org/jetbrains/kotlin/kotlin-compiler-embeddable/$kotlin/kotlin-compiler-embeddable-$kotlin.jar ef19419c765e7ac8404465fa026ca8fc4dbb8a822de0fc79aa53c8dce29f1d02"
  "kotlin-stdlib-$kotlin.jar $maven/org/jetbrains/kotlin/kotlin-stdlib/$kotlin/kotlin-stdlib-$kotlin.jar bd8250210584cb659847dce9cda660f8e9906e5def7fbebcea93dc6dcb6a88a3"
  "kotlin-script-runtime-$kotlin.jar $maven/org/jetbrains/kotlin/kotlin-script-runtime/$kotlin/kotlin-script-runtime-$kotlin.jar a658cf5902a1525a06c264a5e42b437e97a6679ddeef8ca641246f270cf6a013"
  "kotlin-daemon-embeddable-$kotlin.jar $maven/org/jetbrains/kotlin/kotlin-daemon-embeddable/$kotlin/kotlin-daemon-embeddable-$kotlin.jar 7b3ef24674e5bcffcadfc4e43202ea314194939ecbcdd90a4770b2f1b04e0d07"
  "kotlin-reflect-$kotlin.jar $maven/org/jetbrains/kotlin/kotlin-reflect/$kotlin/kotlin-reflect-$kotlin.jar 7c9e8bda3cafa85b65692065acd22578b2843292b4e4baa8361bdc9175746e88"
  "kotlinx-coroutines-core-jvm-1.8.0.jar $maven/org/jetbrains/kotlinx/kotlinx-coroutines-core-jvm/1.8.0/kotlinx-coroutines-core-jvm-1.8.0.jar 9860906a1937490bf5f3b06d2f0e10ef451e65b95b269f22daf68a3d1f5065c5"
  "annotations-13.0.jar $maven/org/jetbrains/annotations/13.0/annotations-13.0.jar ace2a10dc8e2d5fd34925ecac03e4988b2c0f851650c94b8cef49ba1bd111478"
)
# The test app's own HTTP client, OkHttp and Okio, as ondevice/android/maven_install.json pins them.
okhttp="okhttp-android-5.5.1.aar"
okio="okio-jvm-3.18.1.jar"
fetch_pinned "${compiler[@]}" \
  "$okhttp $maven/com/squareup/okhttp3/okhttp-android/5.5.1/$okhttp ce00fd7751cf7e4f28ba73a0287b3cc0c62b8b83f038e428592eeef189513ee1" \
  "$okio $maven/com/squareup/okio/okio-jvm/3.18.1/$okio b97b640557a650d15411f2be29aef558c4e422a83653cb18ba494311dbed18be" \
  "$framework $maven/org/robolectric/android-all-instrumented/16-robolectric-13921718-i7/$framework 16f1f751643d1d3d5592008846bbdfc1e57cff15e6ec303d26584de3b6ac25ec" \
  "r8-9.6.3.jar https://maven.google.com/com/android/tools/r8/9.6.3/r8-9.6.3.jar 1b6a1ae2e088c7821256c71e1e5df7b0d0b1e4ed397bede779bfe116754895ac"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
compiler_path=""
for p in "${compiler[@]}"; do compiler_path+="${compiler_path:+:}$cache/${p%% *}"; done
std=$cache/kotlin-stdlib-$kotlin.jar
mkdir -p "$work/stubs"
# The two interfaces Robolectric's build of the framework adds to its classes: compiled against, left out of the dex.
javac --release 17 -nowarn -Xlint:none -d "$work/stubs" "$here"/stubs/org/robolectric/internal/bytecode/*.java
# The JDK as the library, for what the Kotlin library overrides. R8 can't read Robolectric's framework, and only
# misses it for the program's own classes, which are all kept.
java_home=$(java -XshowSettings:properties -version 2>&1 | sed -n 's/^ *java\.home = //p')

unzip -q -d "$work/okhttp" "$cache/$okhttp" classes.jar
# Builds $work/$1/classes.dex from the Kotlin files after it, with the jars in `libs` put in.
dex() {
  local out=$work/$1
  shift
  mkdir -p "$out/classes"
  java -cp "$compiler_path" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler -no-stdlib -no-reflect -nowarn \
    -Xskip-metadata-version-check -jvm-target 17 -module-name hostapp \
    -cp "$cache/$framework:$work/stubs:$std$(printf ':%s' ${libs[@]+"${libs[@]}"})" -d "$out/classes" "$@"
  jar --create --file "$out/classes.jar" --date 2026-01-01T00:00:00Z -C "$out/classes" simee
  if ! java -cp "$cache/r8-9.6.3.jar" com.android.tools.r8.R8 --release --min-api 26 --lib "$java_home" \
    --pg-conf "$here/keep.txt" --output "$out" "$out/classes.jar" "$std" ${libs[@]+"${libs[@]}"} 2>"$work/r8.log"; then
    tail -20 "$work/r8.log" >&2
    exit 1
  fi
}
libs=()
dex app "$here"/src/*.kt
libs=("$work/okhttp/classes.jar" "$cache/$okio")
dex fixture "$here"/fixture/*.kt
src_sha=$(cat "$here"/src/*.kt "$here/keep.txt" "$here"/fixture/*.kt | sha256sum | cut -d' ' -f1)
if ((check)); then
  cmp -s "$work/app/classes.dex" "$here/HostApp.dex" && cmp -s "$work/fixture/classes.dex" "$here/fixture/Broadcasts.dex" && [[ $(cat "$here/HostApp.sha256") == "$src_sha" ]] || {
    echo "a dex is not what its sources build: run crates/emu-hostart/app/build.sh" >&2
    exit 1
  }
  exit 0
fi
cp "$work/app/classes.dex" "$here/HostApp.dex"
cp "$work/fixture/classes.dex" "$here/fixture/Broadcasts.dex"
echo "$src_sha" >"$here/HostApp.sha256"
ls -l "$here/HostApp.dex" "$here/fixture/Broadcasts.dex"
