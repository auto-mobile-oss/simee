#!/usr/bin/env bash
# Builds the on-device projects (ondevice/, #2453) and prints where the artifacts are:
#
#   scripts/ondevice-build.sh [--out DIR] [--test] [android] [ios]   # default: every platform this host can build
#
#   android  ondevice/android: `./gradlew assembleDebug`; copies each module's debug APK to
#            DIR/android/. Needs a JDK 21 (JAVA_HOME or `java`) and an Android SDK (ANDROID_HOME,
#            ANDROID_SDK_ROOT, or the SDK Android Studio installs). With --test, also runs the
#            modules' unit tests (`testDebugUnitTest` for the Android modules, `test` for the JVM ones).
#   ios      ondevice/ios: `xcodegen generate`, then `xcodebuild build-for-testing` for the
#            simulator; DerivedData goes to DIR/ios/DerivedData, and the host app, the UI-test
#            runner app and the .xctestrun are listed. macOS with Xcode (DEVELOPER_DIR, else the
#            xcode-select one, else the newest Xcode*.app) and xcodegen only.
#
# DIR defaults to ondevice/out (not tracked). Prints one `<kind> <path>` line per artifact on
# stdout; build output goes to stderr. Exit 2 for a usage error, 1 for a failed or unavailable build.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/ondevice/out"
run_tests=0
targets=()
while [[ $# -gt 0 ]]; do
  case $1 in
    --out)
      [[ $# -ge 2 ]] || {
        echo "--out needs a directory" >&2
        exit 2
      }
      out=$2
      shift 2
      ;;
    --test)
      run_tests=1
      shift
      ;;
    android | ios)
      targets+=("$1")
      shift
      ;;
    -h | --help)
      sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "usage: scripts/ondevice-build.sh [--out DIR] [--test] [android] [ios]" >&2
      exit 2
      ;;
  esac
done
if [[ ${#targets[@]} -eq 0 ]]; then
  targets=(android)
  [[ $(uname -s) == Darwin ]] && targets+=(ios)
fi
mkdir -p "$out"
out=$(cd "$out" && pwd)

build_android() {
  if [[ -z ${ANDROID_HOME:-} && -z ${ANDROID_SDK_ROOT:-} ]]; then
    local d
    for d in "$HOME/Library/Android/sdk" "$HOME/Android/Sdk"; do
      if [[ -d $d ]]; then
        export ANDROID_HOME=$d
        break
      fi
    done
  fi
  if [[ -z ${ANDROID_HOME:-} && -z ${ANDROID_SDK_ROOT:-} ]]; then
    echo "android: no Android SDK: set ANDROID_HOME (docs/development.md \"On-device projects\")" >&2
    return 1
  fi
  local tasks=(assembleDebug)
  # Debug variants only: the release unit tests run R8 and the baseline-profile checks (minutes).
  ((run_tests)) && tasks+=(testDebugUnitTest :protocol:test :test-plan-validation:test :junit-runner:test)
  (cd "$root/ondevice/android" && ./gradlew --no-daemon --console=plain "${tasks[@]}") >&2
  mkdir -p "$out/android"
  local apk
  while IFS= read -r apk; do
    cp "$apk" "$out/android/"
    echo "android-apk $out/android/$(basename "$apk")"
  done < <(find "$root/ondevice/android" -path '*/build/outputs/apk/debug/*.apk' -type f | sort)
}

build_ios() {
  if [[ $(uname -s) != Darwin ]]; then
    echo "ios: needs macOS with Xcode" >&2
    return 1
  fi
  if ! command -v xcodegen >/dev/null; then
    echo "ios: xcodegen not found (brew install xcodegen)" >&2
    return 1
  fi
  # Xcode: DEVELOPER_DIR, else the xcode-select one when it works, else the newest Xcode*.app.
  if [[ -z ${DEVELOPER_DIR:-} ]] && ! xcodebuild -version >/dev/null 2>&1; then
    local app
    app=$(find /Applications "$HOME/Applications" -maxdepth 1 -name 'Xcode*.app' 2>/dev/null | sort -V | tail -n 1)
    [[ -n $app ]] || {
      echo "ios: no usable Xcode (set DEVELOPER_DIR)" >&2
      return 1
    }
    export DEVELOPER_DIR=$app/Contents/Developer
  fi
  local dd="$out/ios/DerivedData"
  mkdir -p "$out/ios"
  (
    cd "$root/ondevice/ios"
    xcodegen generate --quiet
    xcodebuild -project OnDevice.xcodeproj -scheme Placeholder -destination 'generic/platform=iOS Simulator' \
      -derivedDataPath "$dd" build-for-testing
  ) >&2
  local p
  for p in "$dd"/Build/Products/Debug-iphonesimulator/*.app "$dd"/Build/Products/*.xctestrun; do
    [[ -e $p ]] || continue
    case $p in
      *.xctestrun) echo "ios-xctestrun $p" ;;
      *-Runner.app) echo "ios-ui-test-runner $p" ;;
      *) echo "ios-app $p" ;;
    esac
  done
}

for t in "${targets[@]}"; do
  "build_$t"
done
