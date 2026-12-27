#!/usr/bin/env bash
# Builds OUT/loadertest.dex from src/*.kt with the pinned compiler and framework ../build.sh uses.
#   build.sh OUT
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
cache=${SIMEE_RUNNER_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/runner}
kotlin=2.4.21
compiler=""
for j in "$cache"/kotlin-*-"$kotlin".jar "$cache"/kotlinx-coroutines-core-jvm-*.jar "$cache"/annotations-*.jar; do compiler+="${compiler:+:}$j"; done
framework=$(echo "$cache"/android-all-instrumented-16-*.jar)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/classes" "$work/stubs" "$1"
javac --release 17 -nowarn -Xlint:none -d "$work/stubs" "$here"/../stubs/org/robolectric/internal/bytecode/*.java
java -cp "$compiler" org.jetbrains.kotlin.cli.jvm.K2JVMCompiler -no-stdlib -no-reflect -nowarn -Xskip-metadata-version-check \
  -jvm-target 17 -cp "$framework:$work/stubs:$cache/kotlin-stdlib-$kotlin.jar" -d "$work/classes" "$here"/src/*.kt
jar --create --file "$work/classes.jar" -C "$work/classes" loadertest
printf '%s\n' '-keep class loadertest.** { *; }' '-dontobfuscate' '-dontoptimize' '-keepattributes *Annotation*' '-dontwarn **' '-ignorewarnings' >"$work/keep.txt"
java_home=$(java -XshowSettings:properties -version 2>&1 | sed -n 's/^ *java\.home = //p')
java -cp "$cache"/r8-9.6.3.jar com.android.tools.r8.R8 --release --min-api 26 --lib "$java_home" --pg-conf "$work/keep.txt" \
  --output "$work" "$work/classes.jar" "$cache/kotlin-stdlib-$kotlin.jar" 2>"$work/log" || { tail -20 "$work/log" >&2; exit 1; }
mv "$work/classes.dex" "$1/loadertest.dex"
