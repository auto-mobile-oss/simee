#!/usr/bin/env bash
# Builds the on-device projects (ondevice/, #2453) and prints where the artifacts are:
#
#   scripts/ondevice-build.sh [--out DIR] [--test] [--bazel] [android] [ios | ios:VARIANT,...]   # default: every platform this host can build
#
#   android  ondevice/android, with Bazel (docs/bazel.md "On-device Android"): each app's debug APK,
#            copied to DIR/android/ (an app in a subdirectory by its path: playground/app is
#            playground-app-debug.apk). Needs `bazel` (or bazelisk under that name) and nothing else: Bazel
#            downloads the Android SDK, JDK and Kotlin it pins. With --test, also runs the modules'
#            unit tests; Bazel's cache skips the ones no change reached. BAZEL_FLAGS and
#            BAZEL_STARTUP_FLAGS add flags to every bazel command (`--config=cache`: the remote cache).
#            Compiles and tests run on grotz when its address and key are in ~/.config/simee/grotz.bazelrc or
#            user.bazelrc (docs/bazel.md "Using grotz") and BAZEL_FLAGS has no --config=cache or rbe of its own, and here
#            when they aren't, when grotz doesn't answer, or with SIMEE_GROTZ=off.
#            APKs carry Bazel's debug key, the same on every machine. With a release keystore
#            configured (RELEASE_KEYSTORE_PATH, RELEASE_KEYSTORE_PASSWORD, RELEASE_KEY_ALIAS and
#            RELEASE_KEY_PASSWORD, in the environment or ~/.gradle/gradle.properties), CtrlProxy and the
#            playground carry that key.
#   ios      ondevice/ios: `xcodegen generate`, then `xcodebuild build-for-testing` for the
#            simulator: the placeholder (DIR/ios/DerivedData), and CtrlProxy's XCTest runner
#            (ondevice/ios/control-proxy, #2455) in its four variants, iphone, tvos, visionos and
#            watchos (DIR/ios/ctrlproxy/DerivedData); `ios:<variant>,...` builds only those (iphone,
#            tvos, visionos, watchos; not the placeholder). `ios:prototype-agent`, never part of the
#            default, builds the prototype agent (ondevice/ios/prototype-agent, #2528): an ad-hoc
#            signed simulator dylib for this host's architecture,
#            DIR/ios/prototype-agent/AutoMobilePrototypeAgent.dylib, which `prototype_launch`
#            inserts (minutes; needs Xcode's Metal Toolchain, not xcodegen). `ios:prototype-viewer`
#            builds the app that shows one prototype (its Viewer directory, #4052) the same way,
#            DIR/ios/prototype-viewer/PrototypeViewer.app. `ios:protoviewer` builds ProtoViewer, the
#            library app for saved prototypes, DIR/ios/protoviewer/ProtoViewer.app. `ios:fixtures` builds
#            AutoMobile's fixture apps (ondevice/ios/FIXTURES.md, #2488), always with Bazel, and copies
#            them to DIR/ios/fixtures/<name>.app; the default does so only with --bazel. Each host app, UI-test runner app and
#            .xctestrun is listed. macOS with Xcode (DEVELOPER_DIR, else the xcode-select one, else
#            the newest Xcode*.app); one not in XCODE_SUPPORTED gives way to an installed supported
#            Xcode, else builds with a warning (ONDEVICE_ANY_XCODE=1 keeps the selected one),
#            with each variant's simulator platform installed, and xcodegen only. With --test,
#            also runs control-proxy's, sdk-wire's and prototype-agent's SwiftPM unit tests on the Mac, and
#            compiles the whole prototype agent, viewer and ProtoViewer for the simulator.
#            --bazel builds and tests with Bazel instead (docs/bazel.md "On-device iOS"): the same
#            apps and UI-test bundles (`ios:<variant>,...` narrows them; the prototype agent still
#            builds as above), the SwiftPM tests as `swift_test` targets, Swift compiled
#            incrementally in persistent workers, and no xcodegen. It lists each .app and .xctest
#            bundle; the .xctestrun that `ctrlproxy` reads comes only from xcodebuild. BAZEL_FLAGS
#            and BAZEL_STARTUP_FLAGS add flags to every bazel command. (Android always builds with Bazel.)
#
# The iOS half keeps to ONDEVICE_JOBS cores (default: the cores of the waaagh grant it runs in,
# WAAAGH_BUILD_CORES; unset, every tool takes its own default).
#
# DIR defaults to ondevice/out (not tracked). Prints one `<kind> <path>` line per artifact on
# stdout; build output goes to stderr. Exit 2 for a usage error, 1 for a failed or unavailable build.
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
out="$root/ondevice/out"
run_tests=0
use_bazel=0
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
      sed -n '2,44p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "usage: scripts/ondevice-build.sh [--out DIR] [--test] [--bazel] [android] [ios | ios:VARIANT,...]" >&2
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

# The modules whose unit tests --test runs.
ANDROID_TEST_MODULES="protocol test-plan-validation junit-runner prototype-compose prototype-map-maplibre prototype-video-media3 prototype-recorder prototype-saved prototype-app-shell prototype-app-shell/map protoviewer auto-mobile-sdk control-proxy"

# A release signing value: the environment's $1, else the one in the user's gradle.properties, where
# Android projects keep it.
signing_value() {
  local f="${GRADLE_USER_HOME:-$HOME/.gradle}/gradle.properties"
  if [[ -n ${!1:-} ]]; then
    printf '%s' "${!1}"
  elif [[ -f $f ]] && grep -qE "^[[:space:]]*$1[[:space:]]*[=:]" "$f"; then
    sed -nE "s/^[[:space:]]*$1[[:space:]]*[=:][[:space:]]*//p" "$f" | tail -n 1 | tr -d '\r\n' | sed -E 's/\\(.)/\1/g'
  fi
}

# Signs the APKs given with the release key, when a whole one is configured. The key stays out of
# Bazel's actions and caches: apksigner runs after the build and reads the passwords from its environment.
release_sign() {
  local store alias pass key_pass apk
  store=$(signing_value RELEASE_KEYSTORE_PATH)
  pass=$(signing_value RELEASE_KEYSTORE_PASSWORD)
  alias=$(signing_value RELEASE_KEY_ALIAS)
  key_pass=$(signing_value RELEASE_KEY_PASSWORD)
  [[ -z $store || $store == /* ]] || store="$root/ondevice/android/$store"
  [[ -n $store && -f $store && -n $pass && -n $alias && -n $key_pass ]] || return 0
  for apk in "$@"; do
    # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
    (cd "$root" && SIMEE_KS_PASS=$pass SIMEE_KEY_PASS=$key_pass bazel ${BAZEL_STARTUP_FLAGS:-} run --config=android ${BAZEL_FLAGS:-} \
      --ui_event_filters=-info @androidsdk//:apksigner -- sign --ks "$store" --ks-key-alias "$alias" \
      --ks-pass env:SIMEE_KS_PASS --key-pass env:SIMEE_KEY_PASS "$apk") >&2
    echo "android: signed $(basename "$apk") with the release key" >&2
  done
}

# Where grotz's address and key are, if they are: this checkout's user.bazelrc (which .bazelrc imports), else one
# file for every checkout.
grotz_rc() {
  local f
  [[ ${SIMEE_GROTZ:-} != off && ! " ${BAZEL_FLAGS:-}" =~ " --config="(cache|rbe) ]] || return 0
  for f in "$root/user.bazelrc" "$HOME/.config/simee/grotz.bazelrc"; do
    if [[ -f $f ]] && grep -q '^build:rbe --remote_executor=' "$f"; then
      echo "$f"
      return
    fi
  done
}

# The APKs and tests. Each APK is copied under the name the Android Gradle plugin would give it.
build_android() {
  command -v bazel >/dev/null || {
    echo "android: bazel not found (bazelisk provides it: brew install bazelisk)" >&2
    return 1
  }
  local targets=(//ondevice/android:apks) cmd=build m started status=0
  if ((run_tests)); then
    cmd='test'
    targets+=(//ondevice/android:dependency_boundaries //bazel/android/testing:runner_test //bazel/android/testing:host_art_dexer_test)
    for m in $ANDROID_TEST_MODULES; do targets+=("//ondevice/android/$m:tests"); done
  fi
  mkdir -p "$out/android"
  started="$out/android/.started"
  : >"$started"
  # The rc file is a word of its own (a home directory may have a space in it); --config=android is there to
  # keep the list from being empty, which bash 3.2 calls unset.
  local rc startup=() flags=(--config=android)
  rc=$(grotz_rc)
  if [[ -n $rc ]]; then
    [[ $rc == "$root/user.bazelrc" ]] || startup=("--bazelrc=$rc")
    flags+=(--config=rbe-android)
    echo "android: building on grotz (SIMEE_GROTZ=off builds here)" >&2
  fi
  # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
  (cd "$root" && bazel ${startup[@]+"${startup[@]}"} ${BAZEL_STARTUP_FLAGS:-} "$cmd" "${flags[@]}" ${BAZEL_FLAGS:-} "${targets[@]}") >&2 || status=$?
  # Bazel's exit codes for a remote service that failed or can't be reached, or lost a file: 32, 34, 39.
  if [[ -n $rc && $status =~ ^(32|34|39)$ ]]; then
    echo "android: grotz failed (Bazel's exit code $status); building here instead" >&2
    startup=() flags=(--config=android) status=0
    # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
    (cd "$root" && bazel ${BAZEL_STARTUP_FLAGS:-} "$cmd" "${flags[@]}" ${BAZEL_FLAGS:-} "${targets[@]}") >&2 || status=$?
  fi
  # Bazel leaves out the log of a failed target past 1 MB: say which tests failed again, from their reports (#5027).
  if ((status)) && ((run_tests)) && [ -d "$root/bazel-testlogs/ondevice/android" ]; then
    python3 "$root/scripts/ondevice-test-failures.py" "$root/bazel-testlogs/ondevice/android" "$started" >&2 || true
  fi
  rm -f "$started"
  ((status == 0)) || return "$status"
  local apk module name
  # A --profile in BAZEL_FLAGS is the build's: this listing would write over it.
  # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
  while IFS= read -r apk; do
    module=${apk#bazel-out/*/bin/ondevice/android/}
    module=${module%/*}
    case $module in
      prototype-app-shell) name=prototype-app-shell-base-debug.apk ;; # the template `base`; `map` is in map/
      *) name=${module//\//-}-debug.apk ;;
    esac
    cp "$root/$apk" "$out/android/$name"
    chmod u+w "$out/android/$name"
    echo "android-apk $out/android/$name"
  done < <(cd "$root" && bazel ${startup[@]+"${startup[@]}"} ${BAZEL_STARTUP_FLAGS:-} cquery "${flags[@]}" ${BAZEL_FLAGS:-} --profile=/dev/null --output=files //ondevice/android:apks 2>/dev/null | grep '\.apk$' | grep -v '_unsigned\.apk$' | sort)
  release_sign "$out/android/control-proxy-debug.apk" "$out/android/playground-app-debug.apk"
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

# The contract the prototype agent carries, as an untracked Swift file among its sources (#4056).
write_prototype_contract() {
  local agent="$root/ondevice/ios/prototype-agent" schemas="$root/ondevice/schemas"
  "$agent/contract-swift.sh" "$agent/Sources/AutoMobilePrototypeAgentCore/PrototypeContractData.swift" \
    "$schemas/prototype-spec-contract.json" "$schemas/prototype-platform-permissions.json"
}

# The prototype agent's Swift sources, its UIKit-free core and the UIKit half, each ended by a NUL.
# With `viewer`, the viewer app's too.
prototype_agent_swift() {
  local agent="$root/ondevice/ios/prototype-agent" dirs
  dirs=("$agent/Sources/AutoMobilePrototypeAgentCore" "$agent/Sources/AutoMobilePrototypeAgent")
  [[ ${1:-} != viewer ]] || dirs+=("$agent/Viewer")
  find "${dirs[@]}" -name '*.swift' -print0 | sort -z
}

# Compiles the agent and the viewer app for the simulator, unoptimized and unlinked, with an empty
# stand-in for the effects: the Mac tests never see their UIKit half, and this needs no Metal
# Toolchain. The contract must be written.
check_prototype_agent() {
  local dir sdk swift=() f jobs=${xcode_jobs[1]:-$(getconf _NPROCESSORS_ONLN)}
  mkdir -p "$1"
  dir=$(cd "$1" && pwd)
  sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
  echo 'enum PrototypeEffectsMetallib { static let base64 = "" }' >"$dir/PrototypeEffectsMetallib.swift"
  while IFS= read -r -d '' f; do swift+=("$f"); done < <(prototype_agent_swift viewer)
  # Files in batches, one a core, each to an object in the directory it runs in.
  (
    cd "$dir"
    xcrun --sdk iphonesimulator swiftc -target "$(uname -m)-apple-ios17.0-simulator" -sdk "$sdk" -swift-version 6 \
      -warnings-as-errors -Onone -enable-batch-mode -j "$jobs" -module-name AutoMobilePrototypeAgent \
      -parse-as-library -c "${swift[@]}" "$dir/PrototypeEffectsMetallib.swift"
  ) >&2
  # ProtoViewer too, linked and checked, so CI sees what it must leave out.
  build_protoviewer "$dir/protoviewer" check >&2
}

# ProtoViewer (ondevice/ios/prototype-agent/ProtoViewer, #4052), as upstream's
# scripts/ios/protoviewer-build.sh builds it: the library app for saved prototypes, for this host's
# architecture and the iOS 17 simulator, ad-hoc signed. Unlike the dylib and the viewer it has no
# Loader.c, PrototypeAgent.swift, PrototypeServer.swift or the core's PrototypeViewerHost.swift (no
# loopback listener, no token file), and it is never built with PROTOVIEWER_ALLOW_CLEARTEXT. With `check` it is unoptimized, with an empty
# stand-in for the effects, so it needs no Metal Toolchain. Prints `protoviewer-app <path>`.
build_protoviewer() {
  local dir=$1 mode=${2:-} agent="$root/ondevice/ios/prototype-agent" sdk gen f symbols catalog swift=() flags=(-O)
  local viewer="$agent/ProtoViewer" app="$dir/ProtoViewer.app" jobs=${xcode_jobs[1]:-$(getconf _NPROCESSORS_ONLN)}
  write_prototype_contract
  rm -rf "$app"
  mkdir -p "$app"
  sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
  if [[ $mode == check ]]; then
    gen="$dir/PrototypeEffectsMetallib.swift"
    echo 'enum PrototypeEffectsMetallib { static let base64 = "" }' >"$gen"
    flags=(-Onone -whole-module-optimization -num-threads "$jobs")
  else
    gen=$(prototype_effects "$dir") || return 1
  fi
  while IFS= read -r -d '' f; do
    case ${f##*/} in
      PrototypeAgent.swift | PrototypeServer.swift | PrototypeViewerHost.swift) ;;
      *) swift+=("$f") ;;
    esac
  done < <({
    prototype_agent_swift
    find "$viewer" -name '*.swift' -print0
  })
  xcrun --sdk iphonesimulator swiftc -target "$(uname -m)-apple-ios17.0-simulator" -sdk "$sdk" -swift-version 6 \
    -warnings-as-errors "${flags[@]}" -parse-as-library -module-name AutoMobileProtoViewer \
    -Xlinker -sectcreate -Xlinker __TEXT -Xlinker __entitlements -Xlinker "$viewer/ProtoViewer.entitlements" \
    -o "$app/ProtoViewer" "${swift[@]}" "$gen" >&2
  symbols=$(xcrun --sdk iphonesimulator nm "$app/ProtoViewer")
  if grep -qE 'am_prototype_agent_start|PrototypeServer|PrototypeEndpoint|NWListener|nw_listener' <<<"$symbols"; then
    echo "ios: ProtoViewer must not carry the injected agent's loader or its server" >&2
    return 1
  fi
  cp "$viewer/Info.plist" "$viewer/PrivacyInfo.xcprivacy" "$app/"
  for catalog in Localizable InfoPlist; do
    xcrun xcstringstool compile "$viewer/$catalog.xcstrings" --output-directory "$app" >&2
  done
  python3 -I "$agent/Viewer/icons.py" "$app" ProtoViewerIcon
  codesign --force --sign - "$app" >&2
  echo "protoviewer-app $app"
}

# Writes the effect presets, compiled to a metallib, as a Swift file in DIR and prints its path.
prototype_effects() {
  local dir=$1
  if ! xcrun --sdk iphonesimulator metal --version >/dev/null 2>&1; then
    echo "ios: the prototype agent and viewer need Xcode's Metal Toolchain: xcodebuild -downloadComponent metalToolchain" >&2
    return 1
  fi
  xcrun --sdk iphonesimulator metal -c -std=metal3.1 -mios-simulator-version-min=17.0 \
    "$root/ondevice/ios/prototype-agent/Shaders/PrototypeEffects.metal" -o "$dir/PrototypeEffects.air" >&2
  xcrun --sdk iphonesimulator metallib "$dir/PrototypeEffects.air" -o "$dir/PrototypeEffects.metallib" >&2
  {
    echo "// Generated by scripts/ondevice-build.sh; do not edit or commit."
    echo "enum PrototypeEffectsMetallib {"
    printf '    static let base64 = "'
    base64 <"$dir/PrototypeEffects.metallib" | tr -d '\n'
    echo '"'
    echo "}"
  } >"$dir/PrototypeEffectsMetallib.swift"
  echo "$dir/PrototypeEffectsMetallib.swift"
}

# The prototype agent (ondevice/ios/prototype-agent, #2528), as upstream's
# scripts/ios/prototype-agent-build.sh builds it: Loader.c and every Swift source of the agent and
# its UIKit-free core in one module, plus the effect presets compiled to a metallib and embedded as
# base64 (no bundle for a resource beside an injected dylib), linked as one dylib for this host's
# architecture and the iOS 17 simulator, then ad-hoc signed (a simulator loads an ad-hoc signed
# library; code signing keeps it off physical devices). Prints `prototype-agent-dylib <path>`.
build_prototype_agent() {
  write_prototype_contract
  local dir=$1 src="$root/ondevice/ios/prototype-agent" sdk target gen
  mkdir -p "$dir"
  sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
  target="$(uname -m)-apple-ios17.0-simulator"
  gen=$(prototype_effects "$dir") || return 1
  xcrun --sdk iphonesimulator clang -target "$target" -isysroot "$sdk" \
    -c "$src/Sources/AutoMobilePrototypeAgent/Loader.c" -o "$dir/Loader.o" >&2
  local swift=()
  while IFS= read -r -d '' f; do swift+=("$f"); done < <(prototype_agent_swift)
  xcrun --sdk iphonesimulator swiftc -target "$target" -sdk "$sdk" -swift-version 6 -warnings-as-errors -O \
    -module-name AutoMobilePrototypeAgent -emit-library \
    -Xlinker -install_name -Xlinker @rpath/AutoMobilePrototypeAgent.dylib \
    -o "$dir/AutoMobilePrototypeAgent.dylib" "${swift[@]}" "$gen" "$dir/Loader.o" >&2
  codesign --force --sign - "$dir/AutoMobilePrototypeAgent.dylib" >&2
  echo "prototype-agent-dylib $dir/AutoMobilePrototypeAgent.dylib"
}

# The viewer (ondevice/ios/prototype-agent/Viewer, #4052), as upstream's
# scripts/ios/prototype-viewer-build.sh builds it: a simulator app of its own that shows one prototype,
# the agent's Swift sources and the viewer's in one module, without Loader.c. It is the template each
# prototype's app is made from, so its icons are loose files and it has no asset catalog. A simulator
# reads an app's entitlements from its executable (`__TEXT,__entitlements`), not from its signature.
# Prints `prototype-viewer-app <path>`.
build_prototype_viewer() {
  write_prototype_contract
  local dir=$1 viewer="$root/ondevice/ios/prototype-agent/Viewer" sdk gen f swift=()
  local app="$dir/PrototypeViewer.app"
  mkdir -p "$app"
  sdk=$(xcrun --sdk iphonesimulator --show-sdk-path)
  gen=$(prototype_effects "$dir") || return 1
  # Each prototype's app writes its own id into them, in the same place (`prototype_stamp`): leave room.
  { cat "$viewer/Viewer.entitlements" && printf '%512s\n' ''; } >"$dir/Viewer.entitlements"
  while IFS= read -r -d '' f; do swift+=("$f"); done < <(prototype_agent_swift viewer)
  xcrun --sdk iphonesimulator swiftc -target "$(uname -m)-apple-ios17.0-simulator" -sdk "$sdk" -swift-version 6 \
    -warnings-as-errors -O -parse-as-library -module-name AutoMobilePrototypeViewer \
    -Xlinker -sectcreate -Xlinker __TEXT -Xlinker __entitlements -Xlinker "$dir/Viewer.entitlements" \
    -o "$app/PrototypeViewer" "${swift[@]}" "$gen" >&2
  cp "$viewer/Info.plist" "$app/Info.plist"
  python3 -I "$viewer/icons.py" "$app"
  codesign --force --sign - "$app" >&2
  echo "prototype-viewer-app $app"
}

# AutoMobile's fixture apps (ondevice/ios/FIXTURES.md, #2488), which only Bazel builds, copied to
# DIR/ios/fixtures. Prints `ios-fixture <path>` for each.
build_ios_fixtures() {
  local xcode=$1 app name
  command -v bazel >/dev/null || {
    echo "ios: bazel not found (bazelisk provides it: brew install bazelisk)" >&2
    return 1
  }
  # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
  (cd "$root" && bazel ${BAZEL_STARTUP_FLAGS:-} build ${BAZEL_FLAGS:-} ${bazel_jobs[@]+"${bazel_jobs[@]}"} --xcode_version="$xcode" //ondevice/ios:fixtures) >&2
  mkdir -p "$out/ios/fixtures"
  # shellcheck disable=SC2086 # BAZEL_STARTUP_FLAGS and BAZEL_FLAGS are lists of flags
  while IFS= read -r app; do
    name=${app##*/}
    rm -rf "$out/ios/fixtures/$name"
    cp -R "$root/$app" "$out/ios/fixtures/$name"
    chmod -R u+w "$out/ios/fixtures/$name"
    echo "ios-fixture $out/ios/fixtures/$name"
  done < <(cd "$root" && bazel ${BAZEL_STARTUP_FLAGS:-} cquery ${BAZEL_FLAGS:-} --xcode_version="$xcode" --output=files //ondevice/ios:fixtures 2>/dev/null | grep '\.app$' | sort)
}

# The iOS tools' core limits: no environment variable sets them for Bazel, xcodebuild or swift.
ios_jobs=${ONDEVICE_JOBS:-${WAAAGH_BUILD_CORES:-}}
bazel_jobs=() xcode_jobs=() swift_jobs=()
if [[ $ios_jobs =~ ^[1-9][0-9]*$ ]]; then
  bazel_jobs=("--jobs=$ios_jobs" "--local_resources=cpu=$ios_jobs")
  xcode_jobs=(-jobs "$ios_jobs")
  swift_jobs=(--jobs "$ios_jobs")
fi

build_ios() {
  local v
  for v in ${ios_variants//,/ }; do
    [[ $v == prototype-agent || $v == prototype-viewer || $v == protoviewer || $v == fixtures ]] || grep -q "^$v:" <<<"$CTRLPROXY_VARIANTS" || {
      echo "ios: no variant \`$v\` (iphone, tvos, visionos, watchos, prototype-agent, prototype-viewer, protoviewer, fixtures)" >&2
      exit 2
    }
  done
  if [[ $(uname -s) != Darwin ]]; then
    echo "ios: needs macOS with Xcode" >&2
    return 1
  fi
  # xcodegen generates the placeholder's and CtrlProxy's projects; the prototype agent and the fixtures need none.
  if ((! use_bazel)) && [[ -z $ios_variants || ,$ios_variants, =~ ,(iphone|tvos|visionos|watchos), ]] && ! command -v xcodegen >/dev/null; then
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
  if [[ " $wanted " == *" fixtures "* ]]; then
    build_ios_fixtures "$xcode"
    wanted=${wanted//fixtures/}
    [[ -n ${wanted// /} ]] || ((use_bazel && run_tests)) || return 0
  fi
  if ((use_bazel)); then
    build_ios_bazel "$xcode" "$wanted"
    [[ -n $ios_variants ]] || build_ios_fixtures "$xcode"
    return
  fi
  if [[ -z $wanted ]]; then
    local dd="$out/ios/DerivedData"
    (
      cd "$root/ondevice/ios"
      xcodegen generate --quiet
      xcodebuild -project OnDevice.xcodeproj -scheme Placeholder -destination 'generic/platform=iOS Simulator' \
        ${xcode_jobs[@]+"${xcode_jobs[@]}"} -derivedDataPath "$dd" build-for-testing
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
  if [[ " $wanted " == *" prototype-viewer "* ]]; then
    build_prototype_viewer "$out/ios/prototype-viewer"
    wanted=${wanted//prototype-viewer/}
  fi
  if [[ " $wanted " == *" protoviewer "* ]]; then
    build_protoviewer "$out/ios/protoviewer"
    wanted=${wanted//protoviewer/}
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
        ${xcode_jobs[@]+"${xcode_jobs[@]}"} -derivedDataPath "$cdd" CODE_SIGNING_ALLOWED=NO build-for-testing
    ) >&2
    list_ios_products "$cdd" "Debug-$products" "ctrlproxy-$name" "${scheme}_"
  done
  # The runner's, sdk-wire's and the prototype agent core's SwiftPM unit tests, on the Mac (they read
  # ondevice/test/fixtures).
  if ((run_tests)); then
    local pkg
    write_prototype_contract
    for pkg in sdk-wire control-proxy prototype-agent; do
      swift test ${swift_jobs[@]+"${swift_jobs[@]}"} --package-path "$root/ondevice/ios/$pkg" --scratch-path "$out/ios/spm-$pkg" >&2
    done
    check_prototype_agent "$out/ios/prototype-agent-check"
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
  fi
  if [[ " $wanted " == *" prototype-viewer "* ]]; then
    build_prototype_viewer "$out/ios/prototype-viewer"
    wanted=${wanted//prototype-viewer/}
  fi
  if [[ " $wanted " == *" protoviewer "* ]]; then
    build_protoviewer "$out/ios/protoviewer"
    wanted=${wanted//protoviewer/}
  fi
  [[ -z $ios_variants || -n ${wanted// /} || $run_tests == 1 ]] || return 0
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
  (cd "$root" && bazel ${BAZEL_STARTUP_FLAGS:-} "$cmd" ${BAZEL_FLAGS:-} ${bazel_jobs[@]+"${bazel_jobs[@]}"} --xcode_version="$xcode" \
    --test_tag_filters=-simulator "${targets[@]}") >&2
  if ((run_tests)); then
    write_prototype_contract
    check_prototype_agent "$out/ios/prototype-agent-check"
  fi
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
