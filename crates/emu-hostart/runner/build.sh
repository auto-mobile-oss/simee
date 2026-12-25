#!/usr/bin/env bash
# Builds SimeeRunner.dex from SimeeRunner.java, the checked-in dex the launcher writes beside a run
# (crates/emu-hostart/src/runner.rs): javac against JUnit 4 and the JUnit Platform launcher API,
# then D8 to dex. Neither JUnit is bundled: the tests' own classpath brings it, so the dex holds
# SimeeRunner and its inner classes alone. Needs a JDK 17 or newer and curl; the pinned jars are
# fetched into the cache (SIMEE_RUNNER_CACHE, default ~/.cache/simee/runner) and checked by SHA-256.
#
#   crates/emu-hostart/runner/build.sh           # rewrites SimeeRunner.dex and SimeeRunner.java.sha256
#   crates/emu-hostart/runner/build.sh --check   # fails when either is stale (rebuilds into a temp dir)
#
# A change to SimeeRunner.java needs this run: a test in emu-hostart fails while the recorded
# SHA-256 of the source differs from the source's.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
cache=${SIMEE_RUNNER_CACHE:-${XDG_CACHE_HOME:-$HOME/.cache}/simee/runner}
check=0
[[ ${1:-} == --check ]] && check=1

# name url sha256
pins=(
  "junit-4.13.2.jar https://repo1.maven.org/maven2/junit/junit/4.13.2/junit-4.13.2.jar 8e495b634469d64fb8acfa3495a065cbacc8a0fff55ce1e31007be4c16dc57d3"
  "junit-platform-launcher-1.11.4.jar https://repo1.maven.org/maven2/org/junit/platform/junit-platform-launcher/1.11.4/junit-platform-launcher-1.11.4.jar d7430bd029e7fcced53ee445e4d2d1a8a1e043ea4c4df43b6335a857f79761ae"
  "junit-platform-engine-1.11.4.jar https://repo1.maven.org/maven2/org/junit/platform/junit-platform-engine/1.11.4/junit-platform-engine-1.11.4.jar b1dd998f64f9acadc15966d9cd3d08074662677b3e390f0a38fcbf0bb4c72330"
  "junit-platform-commons-1.11.4.jar https://repo1.maven.org/maven2/org/junit/platform/junit-platform-commons/1.11.4/junit-platform-commons-1.11.4.jar 9edd969b0d0670c54105bc91ae79bd1c6f503e12115faba82073b84c86bbc334"
  "opentest4j-1.3.0.jar https://repo1.maven.org/maven2/org/opentest4j/opentest4j/1.3.0/opentest4j-1.3.0.jar 48e2df636cab6563ced64dcdff8abb2355627cb236ef0bf37598682ddf742f1b"
  "r8-9.6.3.jar https://maven.google.com/com/android/tools/r8/9.6.3/r8-9.6.3.jar 1b6a1ae2e088c7821256c71e1e5df7b0d0b1e4ed397bede779bfe116754895ac"
)
mkdir -p "$cache"
for p in "${pins[@]}"; do
  read -r name url sha <<<"$p"
  if [[ ! -s $cache/$name ]] || [[ $(sha256sum "$cache/$name" | cut -d' ' -f1) != "$sha" ]]; then
    curl -fsSL --retry 3 -o "$cache/$name.part" "$url"
    [[ $(sha256sum "$cache/$name.part" | cut -d' ' -f1) == "$sha" ]] || {
      echo "$name: SHA-256 differs from the pin" >&2
      rm -f "$cache/$name.part"
      exit 1
    }
    mv "$cache/$name.part" "$cache/$name"
  fi
done

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cp_jars=""
for p in "${pins[@]}"; do
  read -r name _ _ <<<"$p"
  [[ $name == r8-* ]] || cp_jars+="${cp_jars:+:}$cache/$name"
done
mkdir -p "$work/classes" "$work/stubs" "$work/dex"
# The few hidden libcore classes the runner names: compiled against, left out of the dex.
javac --release 17 -nowarn -Xlint:none -d "$work/stubs" \
  "$here"/stubs/android/system/*.java "$here"/stubs/libcore/io/*.java
javac --release 17 -nowarn -Xlint:none -cp "$cp_jars:$work/stubs" -d "$work/classes" "$here/SimeeRunner.java"
# --min-api 26: the runner uses nothing newer than ART's own classes, and D8 desugars its lambdas
# for it. No --lib: the framework is reached by reflection.
java -cp "$cache/r8-9.6.3.jar" com.android.tools.r8.D8 --release --min-api 26 --output "$work/dex" "$work"/classes/*.class
src_sha=$(sha256sum "$here/SimeeRunner.java" | cut -d' ' -f1)
if ((check)); then
  cmp -s "$work/dex/classes.dex" "$here/SimeeRunner.dex" || {
    echo "SimeeRunner.dex is not what SimeeRunner.java builds: run crates/emu-hostart/runner/build.sh" >&2
    exit 1
  }
  [[ $(cat "$here/SimeeRunner.java.sha256") == "$src_sha" ]] || {
    echo "SimeeRunner.java.sha256 is stale: run crates/emu-hostart/runner/build.sh" >&2
    exit 1
  }
  exit 0
fi
cp "$work/dex/classes.dex" "$here/SimeeRunner.dex"
echo "$src_sha" >"$here/SimeeRunner.java.sha256"
ls -l "$here/SimeeRunner.dex"
