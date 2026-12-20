#!/usr/bin/env bash
# Builds the on-device projects (ondevice/, #2453) and prints where the artifacts are:
#
#   scripts/ondevice-build.sh [--out DIR] [--test [--changed-since REF]] [--bazel] [android] [ios | ios:VARIANT,...]   # default: every platform this host can build
#
#   android  ondevice/android: `./gradlew assembleDebug`; copies each module's debug APK to
#            DIR/android/ (a module in a subdirectory by its path: playground/app is
#            playground-app-debug.apk). Needs a JDK 21 (JAVA_HOME or `java`) and an Android SDK (ANDROID_HOME,
#            ANDROID_SDK_ROOT, or the SDK Android Studio installs). With --test, also runs the
#            modules' unit tests (`testDebugUnitTest` for the Android modules, `test` for the JVM ones).
#            Gradle runs with its daemon, which stays up after the build (`./gradlew --stop` ends it);
#            with CI set it runs `--no-daemon`.
#            --bazel builds and tests with Bazel instead (docs/bazel.md "On-device Android"): the
#            same APKs and tests, Kotlin's incremental persistent workers, and the remote cache
#            with `--config=cache` in BAZEL_FLAGS, on an Android SDK Bazel downloads itself (no
#            ANDROID_HOME). Bazel's cache picks the tests to run, so it ignores --changed-since.
#            --changed-since REF tests only the modules changed since REF (git diff REF...HEAD):
#            all of them when the build, the catalog or the shared data changed.
#   ios      ondevice/ios: `xcodegen generate`, then `xcodebuild build-for-testing` for the
#            simulator: the placeholder (DIR/ios/DerivedData), and CtrlProxy's XCTest runner
#            (ondevice/ios/control-proxy, #2455) in its four variants, iphone, tvos, visionos and
#            watchos (DIR/ios/ctrlproxy/DerivedData); `ios:<variant>,...` builds only those (iphone,
#            tvos, visionos, watchos; not the placeholder). `ios:prototype-agent`, never part of the
#            default, builds the prototype agent (ondevice/ios/prototype-agent, #2528): an ad-hoc
#            signed simulator dylib for this host's architecture,
#            DIR/ios/prototype-agent/AutoMobilePrototypeAgent.dylib, which `prototype_launch`
#            inserts (minutes; needs Xcode's Metal Toolchain, not xcodegen). Each host app, UI-test runner app and
#            .xctestrun is listed. macOS with Xcode (DEVELOPER_DIR, else the xcode-select one, else
#            the newest Xcode*.app); one not in XCODE_SUPPORTED gives way to an installed supported
#            Xcode, else builds with a warning (ONDEVICE_ANY_XCODE=1 keeps the selected one),
#            with each variant's simulator platform installed, and xcodegen only. With --test,
#            also runs control-proxy's and sdk-wire's SwiftPM unit tests on the Mac.
#            --bazel builds and tests with Bazel instead (docs/bazel.md "On-device iOS"): the same
#            apps and UI-test bundles (`ios:<variant>,...` narrows them; the prototype agent still
#            builds as above), the SwiftPM tests as `swift_test` targets, Swift compiled
#            incrementally in persistent workers, and no xcodegen. It lists each .app and .xctest
#            bundle; the .xctestrun that `ctrlproxy` reads comes only from xcodebuild. BAZEL_FLAGS
#            and BAZEL_STARTUP_FLAGS add flags to every bazel command.
#
# DIR defaults to ondevice/out (not tracked). Prints one `<kind> <path>` line per artifact on
# stdout; build output goes to stderr. Exit 2 for a usage error, 1 for a failed or unavailable build.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/ondevice/out"
run_tests=0
use_bazel=0
changed_since=
targets=()
ios_variants=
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
    --bazel)
      use_bazel=1
      shift
      ;;
    android | ios)
      targets+=("$1")
      shift
      ;;
    ios:*)
      ios_variants=${1#ios:}
      targets+=(ios)
      shift
      ;;
    -h | --help)
      sed -n '2,41p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "usage: scripts/ondevice-build.sh [--out DIR] [--test [--changed-since REF]] [--bazel] [android] [ios | ios:VARIANT,...]" >&2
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
  local all="protocol test-plan-validation junit-runner prototype-compose prototype-saved prototype-map-maplibre prototype-app-shell protoviewer auto-mobile-sdk control-proxy"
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
    protocol:prototype-map-maplibre prototype-compose:prototype-map-maplibre prototype-map-maplibre:protoviewer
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
  # Bazel downloads its own pinned SDK (bazel/android/sdk.bzl); only Gradle needs one installed.
  if ((use_bazel)); then
    build_android_bazel
    return
  fi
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
        control-proxy | prototype-compose | prototype-saved | prototype-map-maplibre | protoviewer | auto-mobile-sdk) tasks+=(":$m:testDebugUnitTest") ;;
        *) ;;
      esac
    done
  fi
  # versionName is simee's own version, so a checkout's APK passes `ctrlproxy_apk`'s version check (#3332).
  local version
  version=$(awk '/^\[workspace.package\]/ {in_pkg = 1; next} /^\[/ {in_pkg = 0} in_pkg && /^version *=/ {gsub(/[" ]/, "", $3); print $3; exit}' "$root/Cargo.toml")
  [[ -n $version ]] || {
    echo "android: no version in Cargo.toml's [workspace.package]" >&2
    return 1
  }
  # CI builds with a fresh daemon each time; a local run keeps Gradle's daemon so the next build is warm.
  local daemon=()
  [[ -n ${CI:-} ]] && daemon=(--no-daemon)
  (cd "$root/ondevice/android" && ./gradlew ${daemon[@]+"${daemon[@]}"} --console=plain "-PVERSION_NAME=$version" "${tasks[@]}") >&2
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

# The APKs and tests with Bazel. Each APK is copied under the name Gradle's build gives it.
build_android_bazel() {
  local targets=(//ondevice/android:apks) cmd=build m
  if ((run_tests)); then
    cmd='test'
    for m in $(changed_since='' test_modules); do targets+=("//ondevice/android/$m:tests"); done
  fi
  # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
  (cd "$root" && bazel ${BAZEL_STARTUP_FLAGS:-} "$cmd" --config=android ${BAZEL_FLAGS:-} "${targets[@]}") >&2
  mkdir -p "$out/android"
  local apk module name
  # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
  while IFS= read -r apk; do
    module=${apk#bazel-out/*/bin/ondevice/android/}
    module=${module%/*}
    case $module in
      prototype-app-shell) name=prototype-app-shell-base-debug.apk ;; # its one flavor, `base`
      *) name=${module//\//-}-debug.apk ;;
    esac
    cp "$root/$apk" "$out/android/$name"
    chmod u+w "$out/android/$name"
    echo "android-apk $out/android/$name"
  done < <(cd "$root" && bazel ${BAZEL_STARTUP_FLAGS:-} cquery --config=android ${BAZEL_FLAGS:-} --output=files //ondevice/android:apks 2>/dev/null | grep '\.apk$' | grep -v '_unsigned\.apk$' | sort)
}

# The Xcode versions (major.minor) the iOS projects are built and tested with: the runner's
# Package.swift needs Swift 6.3 (Xcode 26.4 or later). Add a version once all four variants build
# with it and the iPhone runner runs on a simulator (docs/development.md "On-device projects").
XCODE_SUPPORTED="26.6 27.2"

# CtrlProxy's runner variants: name, scheme, xcodebuild destination, products directory.
CTRLPROXY_VARIANTS="iphone:AutoMobileTest:iOS:iphonesimulator
tvos:AutoMobileTVTest:tvOS:appletvsimulator
visionos:AutoMobileVisionTest:visionOS:xrsimulator
watchos:CtrlProxyWatch:watchOS:watchsimulator"

# Prints `<kind> <path>` for each app, UI-test runner and .xctestrun in DerivedData $1's products
# directory $2 (kind prefix $3); the .xctestrun files whose name starts with $4.
list_ios_products() {
  local p
  for p in "$1/Build/Products/$2"/*.app "$1/Build/Products/$4"*.xctestrun; do
    [[ -e $p ]] || continue
    case $p in
      *.xctestrun) echo "$3-xctestrun $p" ;;
      *-Runner.app) echo "$3-ui-test-runner $p" ;;
      *) echo "$3-app $p" ;;
    esac
  done
}

# Xcode's major.minor version (xcodebuild -version's first line).
xcode_version() {
  xcodebuild -version | awk 'NR == 1 { split($2, v, "."); print v[1] "." (v[2] == "" ? 0 : v[2]) }'
}

# The prototype agent (ondevice/ios/prototype-agent, #2528), as upstream's
# scripts/ios/prototype-agent-build.sh builds it: Loader.c and every Swift source of the agent and
# its UIKit-free core in one module, plus the effect presets compiled to a metallib and embedded as
# base64 (no bundle for a resource beside an injected dylib), linked as one dylib for this host's
# architecture and the iOS 17 simulator, then ad-hoc signed (a simulator loads an ad-hoc signed
# library; code signing keeps it off physical devices). Prints `prototype-agent-dylib <path>`.
build_prototype_agent() {
  local dir=$1 src="$root/ondevice/ios/prototype-agent" sdk target gen
  mkdir -p "$dir"
  sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
  target="$(uname -m)-apple-ios17.0-simulator"
  if ! xcrun --sdk iphonesimulator metal --version >/dev/null 2>&1; then
    echo "ios: the prototype agent needs Xcode's Metal Toolchain: xcodebuild -downloadComponent metalToolchain" >&2
    return 1
  fi
  xcrun --sdk iphonesimulator metal -c -std=metal3.1 -mios-simulator-version-min=17.0 \
    "$src/Shaders/PrototypeEffects.metal" -o "$dir/PrototypeEffects.air" >&2
  xcrun --sdk iphonesimulator metallib "$dir/PrototypeEffects.air" -o "$dir/PrototypeEffects.metallib" >&2
  gen="$dir/PrototypeEffectsMetallib.swift"
  {
    echo "// Generated by scripts/ondevice-build.sh; do not edit or commit."
    echo "enum PrototypeEffectsMetallib {"
    printf '    static let base64 = "'
    base64 <"$dir/PrototypeEffects.metallib" | tr -d '\n'
    echo '"'
    echo "}"
  } >"$gen"
  xcrun --sdk iphonesimulator clang -target "$target" -isysroot "$sdk" \
    -c "$src/Sources/AutoMobilePrototypeAgent/Loader.c" -o "$dir/Loader.o" >&2
  local swift=()
  while IFS= read -r -d '' f; do swift+=("$f"); done < <(find "$src/Sources/AutoMobilePrototypeAgentCore" \
    "$src/Sources/AutoMobilePrototypeAgent" -name '*.swift' -print0 | sort -z)
  xcrun --sdk iphonesimulator swiftc -target "$target" -sdk "$sdk" -swift-version 6 -warnings-as-errors -O \
    -module-name AutoMobilePrototypeAgent -emit-library \
    -Xlinker -install_name -Xlinker @rpath/AutoMobilePrototypeAgent.dylib \
    -o "$dir/AutoMobilePrototypeAgent.dylib" "${swift[@]}" "$gen" "$dir/Loader.o" >&2
  codesign --force --sign - "$dir/AutoMobilePrototypeAgent.dylib" >&2
  echo "prototype-agent-dylib $dir/AutoMobilePrototypeAgent.dylib"
}

build_ios() {
  local v
  for v in ${ios_variants//,/ }; do
    [[ $v == prototype-agent ]] || grep -q "^$v:" <<<"$CTRLPROXY_VARIANTS" || {
      echo "ios: no variant \`$v\` (iphone, tvos, visionos, watchos, prototype-agent)" >&2
      exit 2
    }
  done
  if [[ $(uname -s) != Darwin ]]; then
    echo "ios: needs macOS with Xcode" >&2
    return 1
  fi
  # xcodegen generates the placeholder's and CtrlProxy's projects; the prototype agent alone needs none.
  if ((! use_bazel)) && [[ ${ios_variants//,/ } != prototype-agent ]] && ! command -v xcodegen >/dev/null; then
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
  # A supported Xcode: the selected one, else an installed supported one (a newer Xcode on a
  # runner must not fail the build), else the selected one with a warning.
  local xcode app v
  xcode=$(xcode_version)
  if [[ " $XCODE_SUPPORTED " != *" $xcode "* && ${ONDEVICE_ANY_XCODE:-} != 1 ]]; then
    while IFS= read -r app; do
      v=$(DEVELOPER_DIR=$app/Contents/Developer xcode_version 2>/dev/null) || continue
      if [[ " $XCODE_SUPPORTED " == *" $v "* ]]; then
        echo "ios: using $app (Xcode $v; the selected Xcode $xcode is not in $XCODE_SUPPORTED)" >&2
        export DEVELOPER_DIR=$app/Contents/Developer
        xcode=$v
        break
      fi
    done < <(find /Applications "$HOME/Applications" -maxdepth 1 -name 'Xcode*.app' 2>/dev/null | sort -rV)
  fi
  if [[ " $XCODE_SUPPORTED " != *" $xcode "* ]]; then
    echo "ios: Xcode $xcode is untested (supported: $XCODE_SUPPORTED); building with it" >&2
  fi
  mkdir -p "$out/ios"
  local wanted=${ios_variants//,/ }
  if ((use_bazel)); then
    build_ios_bazel "$xcode" "$wanted"
    return
  fi
  if [[ -z $wanted ]]; then
    local dd="$out/ios/DerivedData"
    (
      cd "$root/ondevice/ios"
      xcodegen generate --quiet
      xcodebuild -project OnDevice.xcodeproj -scheme Placeholder -destination 'generic/platform=iOS Simulator' \
        -derivedDataPath "$dd" build-for-testing
    ) >&2
    list_ios_products "$dd" Debug-iphonesimulator ios Placeholder
    wanted="iphone tvos visionos watchos"
  fi
  # The prototype agent only when asked for by name: minutes of whole-module Swift and the Metal
  # Toolchain, which the default build (CI's on-device step) doesn't need.
  if [[ " $wanted " == *" prototype-agent "* ]]; then
    build_prototype_agent "$out/ios/prototype-agent"
    wanted=${wanted//prototype-agent/}
  fi
  [[ -n ${wanted// /} ]] || return 0
  # CtrlProxy's runner, unsigned like upstream's simulator builds (no signing identity); one
  # DerivedData, so sdk-wire's sources are shared and each platform's products sit side by side.
  local cdd="$out/ios/ctrlproxy/DerivedData" name scheme platform products
  (cd "$root/ondevice/ios/control-proxy" && xcodegen generate --quiet) >&2
  for v in $wanted; do
    IFS=: read -r name scheme platform products < <(grep "^$v:" <<<"$CTRLPROXY_VARIANTS")
    if ! grep -q -- "-sdk $products" <<<"$(xcodebuild -showsdks 2>/dev/null)"; then
      echo "ios: no $platform simulator SDK in this Xcode (Xcode > Settings > Components, or xcodebuild -downloadPlatform $platform)" >&2
      return 1
    fi
    (
      cd "$root/ondevice/ios/control-proxy"
      xcodebuild -project CtrlProxy.xcodeproj -scheme "$scheme" -destination "generic/platform=$platform Simulator" \
        -derivedDataPath "$cdd" CODE_SIGNING_ALLOWED=NO build-for-testing
    ) >&2
    list_ios_products "$cdd" "Debug-$products" "ctrlproxy-$name" "${scheme}_"
  done
  # The runner's and sdk-wire's SwiftPM unit tests, on the Mac (they read ondevice/test/fixtures).
  if ((run_tests)); then
    local pkg
    for pkg in sdk-wire control-proxy; do
      swift test --package-path "$root/ondevice/ios/$pkg" --scratch-path "$out/ios/spm-$pkg" >&2
    done
  fi
}

# The iOS build with Bazel: every app and UI-test bundle of the wanted variants (all of them and the
# placeholder by default) and, with --test, every Mac test of ondevice/ios. Bazel's cache picks
# what reruns. The prototype agent, when asked for, builds as without --bazel.
build_ios_bazel() {
  local xcode=$1 wanted=$2 v name targets=() cmd=build
  if [[ " $wanted " == *" prototype-agent "* ]]; then
    build_prototype_agent "$out/ios/prototype-agent"
    wanted=${wanted//prototype-agent/}
    [[ -n ${wanted// /} || $run_tests == 1 ]] || return 0
  fi
  if [[ -z ${wanted// /} ]]; then
    targets=(//ondevice/ios/...)
  else
    for v in $wanted; do
      IFS=: read -r name _ < <(grep "^$v:" <<<"$CTRLPROXY_VARIANTS")
      targets+=("//ondevice/ios/control-proxy:$(bazel_ios_target "$name")")
    done
  fi
  if ((run_tests)); then
    cmd="test"
    targets+=(//ondevice/ios/...)
  fi
  # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
  (cd "$root" && bazel ${BAZEL_STARTUP_FLAGS:-} "$cmd" ${BAZEL_FLAGS:-} --xcode_version="$xcode" \
    --test_tag_filters=-simulator "${targets[@]}") >&2
  local f
  # shellcheck disable=SC2086 # BAZEL_FLAGS is a list of flags
  while IFS= read -r f; do
    case $f in
      *.app | *.xctest) echo "ios-bazel ${root}/$f" ;;
      *) ;;
    esac
  done < <(cd "$root" && bazel ${BAZEL_STARTUP_FLAGS:-} cquery ${BAZEL_FLAGS:-} --xcode_version="$xcode" --output=files \
    "kind('(ios|tvos|visionos|watchos)_(application|ui_test)', set(${targets[*]}))" 2>/dev/null | sort -u)
}

# A variant's UI-test target (its host app builds with it).
bazel_ios_target() {
  case $1 in
    iphone) echo CtrlProxyUITests ;;
    tvos) echo CtrlProxyTVUITests ;;
    visionos) echo CtrlProxyVisionUITests ;;
    watchos) echo CtrlProxyWatchUITests ;;
    *) return 1 ;;
  esac
}

for t in "${targets[@]}"; do
  "build_$t"
done
