#!/usr/bin/env bash
# Tests for scripts/ondevice-build.sh with a fake bazel: what the Android half and the iOS fixture apps
# (#2488) build and test, the APKs' and apps' names, and which ones a configured release key signs, never naming a password (#4732). Runs on
# any host, no SDK or JDK.
#
#   scripts/test-ondevice-build.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-ondevice-build.XXXXXX")
work=$(cd "$work" && pwd) # as the script prints it: macOS's TMPDIR ends in a slash
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}

# A copy of the script in a fake checkout. The fake bazel records its command lines, and whether a
# signing run was given the passwords in its environment.
mkdir -p "$work/scripts" "$work/ondevice/android" "$work/bin" "$work/home" "$work/apks"
cp "$here/ondevice-build.sh" "$here/ondevice-test-failures.py" "$work/scripts/"
cat >"$work/bin/bazel" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$FAKE_BAZEL_LOG"
[[ " $* " != *" build "*" --config=rbe-android "* || -z ${FAKE_GROTZ_EXIT:-} ]] || exit "$FAKE_GROTZ_EXIT"
case " $* " in
  " test "*) [ -z "${FAKE_BAZEL_FAILS:-}" ] || { bash "$FAKE_BAZEL_FAILS"; exit 3; } ;;
  *" cquery "*//ondevice/ios:fixtures*)
    for a in Playground/Playground CameraPosterInjection/CameraFixture; do
      mkdir -p "bazel-out/ios/bin/ondevice/ios/$a.app"
      : >"bazel-out/ios/bin/ondevice/ios/$a.app/Info.plist"
      chmod -R a-w "bazel-out/ios/bin/ondevice/ios/$a.app"
      echo "bazel-out/ios/bin/ondevice/ios/$a.app"
    done
    ;;
  *" cquery "*)
    for m in control-proxy playground/app prototype-app-shell prototype-app-shell/map wear-fixture; do
      mkdir -p "bazel-out/x/bin/ondevice/android/$m"
      : >"bazel-out/x/bin/ondevice/android/$m/${m##*/}.apk"
      echo "bazel-out/x/bin/ondevice/android/$m/${m##*/}_unsigned.apk"
      echo "bazel-out/x/bin/ondevice/android/$m/${m##*/}.apk"
    done
    ;;
  *" sign "*) [[ $SIMEE_KS_PASS == 'store secret' && $SIMEE_KEY_PASS == key=secret ]] && echo "passwords in the environment" >>"$FAKE_BAZEL_LOG" ;;
esac
STUB
# The iOS half asks which host and which Xcode it is on; no xcodegen is on this PATH's front.
printf '#!/bin/sh\necho Darwin\n' >"$work/bin/uname"
printf '#!/bin/sh\necho "Xcode 27.2"\n' >"$work/bin/xcodebuild"
# The prototype agent's compile: its sources, its contract's writer and a compiler that notes its files.
agent="$work/ondevice/ios/prototype-agent"
mkdir -p "$agent/Sources/AutoMobilePrototypeAgentCore" "$agent/Sources/AutoMobilePrototypeAgent"
: >"$agent/Sources/AutoMobilePrototypeAgentCore/Core.swift"
: >"$agent/Sources/AutoMobilePrototypeAgent/Sheet.swift"
cat >"$agent/contract-swift.sh" <<'STUB'
#!/bin/sh
: >"$1"
STUB
# ProtoViewer's build copies its own files and signs the app.
cp -R "$here/../ondevice/ios/prototype-agent/ProtoViewer" "$agent/"
mkdir -p "$agent/Viewer"
cp "$here/../ondevice/ios/prototype-agent/Viewer/icons.py" "$agent/Viewer/"
printf '#!/bin/sh\n' >"$work/bin/codesign"
chmod +x "$work/bin/codesign"
cat >"$work/bin/xcrun" <<'STUB'
#!/bin/sh
echo "xcrun $*" >>"$FAKE_BAZEL_LOG"
STUB
chmod +x "$work/bin/bazel" "$work/bin/uname" "$work/bin/xcodebuild" "$work/bin/xcrun" "$agent/contract-swift.sh"

# run [NAME=VALUE...] -- ARGS: runs the script with those in its environment.
run() {
  local vars=()
  while [ "$1" != -- ]; do
    vars+=("$1")
    shift
  done
  shift
  rm -f "$work/log"
  env -u WAAAGH_BUILD_CORES -u ONDEVICE_JOBS -u RELEASE_KEYSTORE_PATH -u RELEASE_KEYSTORE_PASSWORD -u RELEASE_KEY_ALIAS -u RELEASE_KEY_PASSWORD -u GRADLE_USER_HOME \
    HOME="$work/home" PATH="$work/bin:$PATH" FAKE_BAZEL_LOG="$work/log" ${vars[@]+"${vars[@]}"} \
    bash "$work/scripts/ondevice-build.sh" --out "$work/out" "$@" >"$work/stdout" 2>"$work/stderr"
}

run -- android
check "builds the APKs with Bazel" "$(grep -qx 'build --config=android //ondevice/android:apks' "$work/log" && echo ok)"
check "prints each APK under its module's path, the unsigned ones left out" "$([ "$(sed "s,$work/out/android/,," "$work/stdout" | tr '\n' ' ')" = \
  'android-apk control-proxy-debug.apk android-apk playground-app-debug.apk android-apk prototype-app-shell-map-debug.apk android-apk prototype-app-shell-base-debug.apk android-apk wear-fixture-debug.apk ' ] && echo ok)"
check "no release key: nothing is signed" "$(grep -q ' sign ' "$work/log" || echo ok)"

run BAZEL_FLAGS=--config=cache -- --bazel --test android
check "--test runs the modules' tests, with BAZEL_FLAGS" \
  "$(grep -q '^test --config=android --config=cache //ondevice/android:apks .*//ondevice/android/protocol:tests .*//ondevice/android/control-proxy:tests$' "$work/log" && echo ok)"

# grotz (#4433): used when its address is known and the caller names no config, with a build here when it fails.
rc="$work/home/.config/simee/grotz.bazelrc"
mkdir -p "${rc%/*}"
echo 'build:rbe --remote_executor=grpcs://example.invalid' >"$rc"
run -- android
check "builds on grotz when its address is in the home directory" \
  "$(grep -qx -- "--bazelrc=$rc build --config=android --config=rbe-android //ondevice/android:apks" "$work/log" &&
    grep -q -- "^--bazelrc=$rc cquery --config=android --config=rbe-android " "$work/log" && echo ok)"
run BAZEL_FLAGS=--config=ci -- android
check "--config=ci doesn't keep a build off grotz" "$(grep -q -- ' build --config=android --config=rbe-android --config=ci ' "$work/log" && echo ok)"
run BAZEL_FLAGS=--profile=/x/build.gz -- android
check "the build keeps its profile: the listing after it writes none" "$(grep -q -- ' build .* --profile=/x/build.gz ' "$work/log" && grep -q -- ' cquery .* --profile=/x/build.gz --profile=/dev/null ' "$work/log" && echo ok)"
run SIMEE_GROTZ=off -- android
check "SIMEE_GROTZ=off builds here" "$(grep -qx 'build --config=android //ondevice/android:apks' "$work/log" && echo ok)"
run BAZEL_FLAGS=--config=cache -- android
check "a caller's own config is left alone" "$(grep -qx 'build --config=android --config=cache //ondevice/android:apks' "$work/log" && echo ok)"
echo 'build:rbe --remote_executor=grpcs://example.invalid' >"$work/user.bazelrc"
run -- android
check "a checkout's own user.bazelrc comes first" "$(grep -qx 'build --config=android --config=rbe-android //ondevice/android:apks' "$work/log" && echo ok)"
rm "$work/user.bazelrc"
run FAKE_GROTZ_EXIT=34 -- android
check "builds here when grotz fails, and lists that build's APKs" \
  "$(grep -qx 'build --config=android //ondevice/android:apks' "$work/log" && grep -q '^cquery --config=android --profile=/dev/null --output' "$work/log" &&
    grep -q 'grotz failed' "$work/stderr" && [ "$(wc -l <"$work/stdout")" -eq 5 ] && echo ok)"
run FAKE_GROTZ_EXIT=1 -- android
check "a build that fails on grotz isn't tried again here" "$([ "$(wc -l <"$work/log")" -eq 1 ] && echo ok)"
rm "$rc"

# A failed run names its failed tests from their reports, whatever Bazel showed (#5027).
logs="$work/bazel-testlogs/ondevice/android"
mkdir -p "$logs/old/tests" "$logs/red/tests/shard_1_of_2" "$logs/green/tests" "$logs/killed/tests"
echo '<testsuites><testsuite><testcase classname="a.Old" name="stale"><failure message="m">m</failure></testcase></testsuite></testsuites>' >"$logs/old/tests/test.xml"
: >"$logs/old/tests/test.log"
touch -t 202001010000 "$logs/old/tests/test.log"
cat >"$work/fails.sh" <<FAILS
cat >"$logs/red/tests/shard_1_of_2/test.xml" <<'XML'
<testsuites><testsuite name="a.Red"><testcase classname="a.Red" name="works"/><testcase classname="a.Red" name="later"><skipped message=""/></testcase>
<testcase classname="a.Red" name="breaks"><failure message="expected 1 &lt; 0">java.lang.AssertionError: expected 1 &lt; 0
	at a.Red.breaks(Red.kt:7)</failure></testcase></testsuite></testsuites>
XML
echo '<testsuites><testsuite><testcase classname="a.Green" name="fine"/></testsuite></testsuites>' >"$logs/green/tests/test.xml"
echo "the last thing it said" >"$logs/killed/tests/test.log"
touch "$logs/red/tests/shard_1_of_2/test.log" "$logs/green/tests/test.log"
FAILS
run FAKE_BAZEL_FAILS="$work/fails.sh" -- --test android
status=$?
check "a failed test run fails, and prints no APK" "$([ "$status" != 0 ] && [ ! -s "$work/stdout" ] && echo ok)"
check "it names the failed test, its stack and its target's counts" \
  "$(grep -qx '== //ondevice/android/red/tests/shard_1_of_2: 3 tests: 1 failed, 1 skipped' "$work/stderr" &&
    grep -qx 'failure a.Red#breaks' "$work/stderr" && grep -q 'at a.Red.breaks(Red.kt:7)' "$work/stderr" &&
    grep -qx 'java.lang.AssertionError: expected 1 < 0' "$work/stderr" && echo ok)"
check "a target killed before its report shows its log's end" "$(grep -qx 'the last thing it said' "$work/stderr" && echo ok)"
check "a passing target and an earlier run's failures are left out" "$(grep -q 'Green\|green\|stale' "$work/stderr" || echo ok)"
rm -rf "$work/bazel-testlogs"

: >"$work/ondevice/android/release.jks"
key=("RELEASE_KEYSTORE_PATH=release.jks" "RELEASE_KEYSTORE_PASSWORD=store secret" "RELEASE_KEY_ALIAS=upload" "RELEASE_KEY_PASSWORD=key=secret")
run "${key[@]}" -- android
signed=$(grep -c "sign --ks $work/ondevice/android/release.jks --ks-key-alias upload .*/\(control-proxy\|playground-app\)-debug.apk$" "$work/log")
check "a release key in the environment signs CtrlProxy and the playground" "$([ "$signed" = 2 ] && [ "$(grep -c ' sign ' "$work/log")" = 2 ] && echo ok)"
check "the passwords go in apksigner's environment" "$([ "$(grep -c '^passwords in the environment$' "$work/log")" = 2 ] && echo ok)"
check "no output or command line has a password" "$(grep -q secret "$work/log" "$work/stdout" "$work/stderr" || echo ok)"

run "${key[@]:0:3}" -- android
check "half a release key signs nothing" "$(grep -q ' sign ' "$work/log" || echo ok)"

# Without Bazel: xcodebuild and swift test take the cap as flags.
cat >"$work/bin/xcodebuild" <<'STUB'
#!/bin/sh
case "$*" in
  -version) echo "Xcode 27.2" ;;
  -showsdks) echo "-sdk iphonesimulator27.2" ;;
  *) echo "xcodebuild $*" >>"$FAKE_BAZEL_LOG" ;;
esac
STUB
cat >"$work/bin/swift" <<'STUB'
#!/bin/sh
echo "swift $*" >>"$FAKE_BAZEL_LOG"
STUB
mkdir -p "$work/ondevice/ios/control-proxy"
printf '#!/bin/sh\n' >"$work/bin/xcodegen"
chmod +x "$work/bin/swift" "$work/bin/xcodegen"
run DEVELOPER_DIR=/none ONDEVICE_JOBS=5 -- --test ios:iphone
check "ONDEVICE_JOBS caps xcodebuild, swift test and the prototype agent's compile" \
  "$(grep -q '^xcodebuild .* -jobs 5 ' "$work/log" && grep -q '^swift test --jobs 5 ' "$work/log" &&
    grep -q '^xcrun .* swiftc .* -j 5 ' "$work/log" && echo ok)"

mkdir -p "$work/home/.gradle"
printf '%s\n' "# comment" "${key[@]/=/ = }" >"$work/home/.gradle/gradle.properties"
run -- android
check "a release key in ~/.gradle/gradle.properties signs them too" "$([ "$(grep -c '^passwords in the environment$' "$work/log")" = 2 ] && echo ok)"

# A grant's cores reach Bazel: it reads no variable for them.
run DEVELOPER_DIR=/none WAAAGH_BUILD_CORES=6 -- --bazel --test ios
check "a waaagh grant caps the iOS build with Bazel" \
  "$([ "$(grep -v cquery "$work/log" | grep -c -- '--jobs=6 --local_resources=cpu=6 --xcode_version=27.2')" = 2 ] && echo ok)"
run WAAAGH_BUILD_CORES=6 -- android
check "a grant leaves the Android build's flags alone" "$(grep -qx 'build --config=android //ondevice/android:apks' "$work/log" && echo ok)"

mkdir -p "$work/out/ios/fixtures/Playground.app"
: >"$work/out/ios/fixtures/Playground.app/stale"
run DEVELOPER_DIR=/none BAZEL_FLAGS=--config=ci -- ios:fixtures
check "ios:fixtures builds the fixture apps with Bazel, and nothing else" \
  "$([ "$(grep -v cquery "$work/log")" = 'build --config=ci --xcode_version=27.2 //ondevice/ios:fixtures' ] && echo ok)"
check "prints each fixture app under its own name" "$([ "$(sed "s,$work/out/ios/fixtures/,," "$work/stdout" | tr '\n' ' ')" = \
  'ios-fixture CameraFixture.app ios-fixture Playground.app ' ] && echo ok)"
check "a fixture app replaces the last build's, writable" \
  "$([ ! -e "$work/out/ios/fixtures/Playground.app/stale" ] && [ -w "$work/out/ios/fixtures/Playground.app/Info.plist" ] && echo ok)"

run DEVELOPER_DIR=/none -- --bazel --test ios
check "the whole iOS build with Bazel copies the fixture apps too" \
  "$(grep -q '^test .*//ondevice/ios/\.\.\.' "$work/log" && grep -q '^ios-fixture .*/Playground.app$' "$work/stdout" && echo ok)"
check "and --test compiles both halves of the prototype agent for the simulator" \
  "$(grep -q '^xcrun --sdk iphonesimulator swiftc .*ios17.0-simulator.*/Sheet.swift.*/Core.swift.*/PrototypeContractData.swift' "$work/log" && echo ok)"

check "and links ProtoViewer without the agent's loader or server" \
  "$(grep -q '^xcrun .* -module-name AutoMobileProtoViewer .*/ProtoViewerApp.swift' "$work/log" &&
    ! grep -q '^xcrun .*AutoMobileProtoViewer .*\(Loader\.c\|/PrototypeAgent\.swift\|/PrototypeServer\.swift\|/PrototypeViewerHost\.swift\)' "$work/log" && echo ok)"

chmod -R u+w "$work"
exit $((fails > 0))
