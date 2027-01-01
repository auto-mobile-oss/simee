#!/usr/bin/env bash
# Builds the checked-in dexes of the programs simee runs on an Android device, SimeeUi.dex and SimeeSettings.dex
# (crates/sim-android/src/ui.rs and settings_agent.rs embed them, so a host needs no JDK and no SDK build-tools):
# javac against a platform's android.jar, then D8.
#
# The same source gives the same bytes: D8 is pinned (the jar crates/emu-hostart's dexes are built with), and so is
# javac's major version, because each writes slightly different classes. The platform only has to have the APIs the
# sources name: those listed below each give the same dex. Needs JDK 21, and curl and unzip for what isn't on this
# host yet: D8 is kept in the cache ../../emu-hostart/pinned.sh names, and the platform comes from ANDROID_HOME when
# it has it.
#
#   crates/sim-android/native/build.sh           # rewrites the dexes and their .sha256 files
#   crates/sim-android/native/build.sh --check   # fails when one is stale (rebuilds into a temp dir)
#
# A change to a source needs this run: a test in sim-android fails while the recorded SHA-256 of a source or its dex
# differs from the file's.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
# shellcheck source=../../emu-hostart/pinned.sh
source "$here/../../emu-hostart/pinned.sh"
check=0
[[ ${1:-} == --check ]] && check=1

jdk=21
r8="r8-9.6.3.jar"
fetch_pinned "$r8 https://maven.google.com/com/android/tools/r8/9.6.3/$r8 1b6a1ae2e088c7821256c71e1e5df7b0d0b1e4ed397bede779bfe116754895ac"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The JDK: JAVA_HOME's, the PATH's or, on a Mac, the one /usr/libexec/java_home finds, whichever is version $jdk.
is_jdk() { [[ $("$1" -version 2>&1) == "javac $jdk"[.\ ]* ]]; }
javac=""
for c in "${JAVA_HOME:-/nonexistent}/bin/javac" "$(command -v javac || true)" \
  "$(/usr/libexec/java_home -v "$jdk" 2>/dev/null || true)/bin/javac"; do
  if [[ -x $c ]] && is_jdk "$c"; then
    javac=$c
    break
  fi
done
[[ -n $javac ]] || {
  echo "no JDK $jdk: set JAVA_HOME to one (another version's javac writes other bytes)" >&2
  exit 1
}

# A platform this gives the same dex with, else the one bazel/android/sdk.bzl pins.
platform=""
for p in 37.1 37.2 36; do
  jar=${ANDROID_HOME:-/nonexistent}/platforms/android-$p/android.jar
  if [[ -s $jar ]]; then
    platform=$jar
    break
  fi
done
if [[ -z $platform ]]; then
  zip="platform-37.1_r01.zip"
  fetch_pinned "$zip https://dl.google.com/android/repository/$zip cadf0a541847820ea3d8ffc5c192562a18376cf9ba510bf9659c772f9a442184"
  platform=$work/android.jar
  unzip -p "$cache/$zip" android-37.1/android.jar >"$platform"
fi

sums() { (cd "$1" && sha256sum "$2.java" "$2.dex"); }

stale=0
for source in "$here/SimeeUi" "$here/SimeeSettings" "$here/../../emu-container/native/SimeeScreen" "$here/../../emu-container/native/SimeeSensors" "$here/../../emu-container/native/SimeeRadio" "$here/../../emu-container/native/SimeeFingerprint" "$here/../../emu-container/native/SimeeAudio"; do
  class=${source##*/} home=${source%/*}
  out=$work/$class
  mkdir -p "$out/classes" "$out/stubs"
  # The classes a device has and the SDK leaves out: compiled against, and not in the dex.
  with=$platform hidden=()
  stubs=()
  case $class in
    SimeeSensors) stubs=("$home"/stubs/android/os/*.java) ;;
    SimeeAudio) stubs=("$home"/stubs/android/media/audiopolicy/*.java) ;;
    *) ;;
  esac
  if ((${#stubs[@]})); then
    "$javac" --release 8 -nowarn -Xlint:none -XDsuppressNotes -encoding UTF-8 -cp "$platform" -d "$out/stubs" "${stubs[@]}"
    with=$out/stubs:$platform hidden=(--classpath "$out/stubs")
  fi
  "$javac" --release 8 -nowarn -Xlint:none -XDsuppressNotes -encoding UTF-8 -cp "$with" -d "$out/classes" "$home/$class.java"
  # --min-api 29: the oldest device the UI server runs on (the settings agent's is 30). Newer APIs are called behind
  # checks of the device's own.
  "$(dirname "$javac")/java" -cp "$cache/$r8" com.android.tools.r8.D8 --release --min-api 29 --lib "$platform" ${hidden[@]+"${hidden[@]}"} \
    --output "$out" "$out"/classes/*.class
  if ((check)); then
    cmp -s "$out/classes.dex" "$home/$class.dex" && [[ $(cat "$home/$class.sha256") == "$(sums "$home" "$class")" ]] || {
      echo "$class.dex is not what $class.java builds: run crates/sim-android/native/build.sh" >&2
      stale=1
    }
  else
    cp "$out/classes.dex" "$home/$class.dex"
    sums "$home" "$class" >"$home/$class.sha256"
    ls -l "$home/$class.dex"
  fi
done
exit "$stale"
