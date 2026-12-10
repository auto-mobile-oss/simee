#!/usr/bin/env bash
# Builds the on-device projects (ondevice/, #2453) and prints where the artifacts are:
#
#   scripts/ondevice-build.sh [--out DIR] [--test [--changed-since REF]] [android] [ios]   # default: every platform this host can build
#
#   android  ondevice/android: `./gradlew assembleDebug`; copies each module's debug APK to
#            DIR/android/ (a module in a subdirectory by its path: playground/app is
#            playground-app-debug.apk). Needs a JDK 21 (JAVA_HOME or `java`) and an Android SDK (ANDROID_HOME,
#            ANDROID_SDK_ROOT, or the SDK Android Studio installs). With --test, also runs the
#            modules' unit tests (`testDebugUnitTest` for the Android modules, `test` for the JVM ones).
#            --changed-since REF tests only the modules changed since REF (git diff REF...HEAD):
#            all of them when the build, the catalog or the shared data changed.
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
changed_since=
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
    --changed-since)
      [[ $# -ge 2 ]] || {
        echo "--changed-since needs a git ref" >&2
        exit 2
      }
      changed_since=$2
      shift 2
      ;;
    android | ios)
      targets+=("$1")
      shift
      ;;
    -h | --help)
      sed -n '2,18p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "usage: scripts/ondevice-build.sh [--out DIR] [--test [--changed-since REF]] [android] [ios]" >&2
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

# The modules whose unit tests run: every one, or with --changed-since the ones a change since REF
# touches. A change to the build, the catalog, the shared data or build-logic touches all of them;
# a module's tests also run when a module it depends on changes.
test_modules() {
  local all="protocol test-plan-validation junit-runner prototype-compose prototype-saved prototype-app-shell protoviewer auto-mobile-sdk control-proxy"
  if [[ -z $changed_since ]]; then
    echo "$all"
    return
  fi
  local files m
  files=$(git -C "$root" diff --name-only "$changed_since...HEAD" -- ondevice scripts/ondevice-build.sh)
  if grep -qE '^(ondevice/android/(build-logic/|gradle/|[^/]+$)|ondevice/(test|schemas|benchmark)/|scripts/ondevice-build\.sh)' <<<"$files"; then
    echo "$all"
    return
  fi
  local hit=" "
  for m in $all; do
    grep -q "^ondevice/android/$m/" <<<"$files" && hit+="$m "
  done
  # Dependents, to a fixed point. Each "dependency:dependent" is a project(...) edge in a module's
  # build.gradle.kts (control-proxy's test edges included).
  local edges="protocol:prototype-compose protocol:prototype-saved protocol:prototype-app-shell protocol:protoviewer protocol:auto-mobile-sdk protocol:control-proxy
    prototype-compose:prototype-saved prototype-compose:prototype-app-shell prototype-compose:protoviewer
    prototype-compose:control-proxy prototype-saved:protoviewer prototype-saved:control-proxy
    auto-mobile-sdk:control-proxy test-plan-validation:junit-runner test-plan-validation:control-proxy
    junit-runner:control-proxy" e grew=1
  while ((grew)); do
    grew=0
    for e in $edges; do
      if [[ $hit == *" ${e%%:*} "* && $hit != *" ${e##*:} "* ]]; then
        hit+="${e##*:} "
        grew=1
      fi
    done
  done
  echo "$hit"
}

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
  if ((run_tests)); then
    local m
    for m in $(test_modules); do
      case $m in
        protocol | test-plan-validation | junit-runner) tasks+=(":$m:test") ;;
        prototype-app-shell) tasks+=(":$m:testBaseDebugUnitTest") ;; # its one flavor, `base`
        control-proxy | prototype-compose | prototype-saved | protoviewer | auto-mobile-sdk) tasks+=(":$m:testDebugUnitTest") ;;
        *) ;;
      esac
    done
  fi
  (cd "$root/ondevice/android" && ./gradlew --no-daemon --console=plain "${tasks[@]}") >&2
  mkdir -p "$out/android"
  # A module in a subdirectory is named for its path with / as -, so `playground/app` is
  # playground-app-debug.apk and no two modules' `app-debug.apk` collide (#2487); the others keep
  # the file name Gradle gave them.
  local apk module name
  while IFS= read -r apk; do
    module=${apk#"$root/ondevice/android/"}
    module=${module%%/build/outputs/apk/*}
    if [[ $module == */* ]]; then name=${module//\//-}-debug.apk; else name=$(basename "$apk"); fi
    cp "$apk" "$out/android/$name"
    echo "android-apk $out/android/$name"
  done < <(find "$root/ondevice/android" \( -path '*/build/outputs/apk/debug/*.apk' -o -path '*/build/outputs/apk/base/debug/*.apk' \) -type f | sort)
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
