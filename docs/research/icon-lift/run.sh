#!/usr/bin/env bash
# Builds the #1841 baseline (the touch probe and its UI tests) and runs one test on a booted
# simulator, keeping the xcresult, the test's output and, for the probe test, the probe's touch log.
# Usage: run.sh <out dir> <udid> [drag|probe] [hold seconds]
#   drag   testDragHomeScreenIcon: XCUITest long-presses and drags a home-screen icon
#   probe  testProbeDrag: the same gesture on the probe app; copies touches.log to <out dir>
# ICONLIFT_ICON, _VELOCITY, _RELEASE and _EDIT in the environment are passed to the test (see
# IconLiftUITests.swift).
# Needs XcodeGen (`brew install xcodegen`) and a full Xcode (DEVELOPER_DIR).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
out=${1:?usage: run.sh <out dir> <udid> [drag|probe] [hold seconds]}
udid=${2:?usage: run.sh <out dir> <udid> [drag|probe] [hold seconds]}
which=${3:-drag}
hold=${4:-1.0}
case "$which" in
  drag) test=testDragHomeScreenIcon ;;
  probe) test=testProbeDrag ;;
  *)
    echo "run.sh: the test is drag or probe" >&2
    exit 2
    ;;
esac
mkdir -p "$out"
out=$(cd "$out" && pwd)
proj="$out/project"
mkdir -p "$proj"
cp -R "$here/project.yml" "$here/Probe" "$here/IconLiftUITests" "$proj/"
xcodegen generate --spec "$proj/project.yml" --project "$proj" --quiet
derived="$out/derived"
dest="platform=iOS Simulator,id=$udid"
xcodebuild build-for-testing -project "$proj/IconLift.xcodeproj" -scheme IconLift \
  -destination "$dest" -derivedDataPath "$derived" -quiet
stamp=$(date +%Y%m%d-%H%M%S)
result="$out/$which-$stamp.xcresult"
TEST_RUNNER_ICONLIFT_HOLD="$hold" TEST_RUNNER_ICONLIFT_ICON="${ICONLIFT_ICON:-}" \
  TEST_RUNNER_ICONLIFT_VELOCITY="${ICONLIFT_VELOCITY:-}" TEST_RUNNER_ICONLIFT_RELEASE="${ICONLIFT_RELEASE:-}" \
  TEST_RUNNER_ICONLIFT_EDIT="${ICONLIFT_EDIT:-}" xcodebuild test-without-building -project "$proj/IconLift.xcodeproj" \
  -scheme IconLift -destination "$dest" -derivedDataPath "$derived" \
  -only-testing "IconLiftUITests/IconLiftUITests/$test" -resultBundlePath "$result" \
  >"$out/$which-$stamp.log" 2>&1 && status=passed || status=failed
grep -h 'ICONLIFT' "$out/$which-$stamp.log" | sed 's/^.*ICONLIFT/ICONLIFT/' || true
if [[ "$which" == probe ]]; then
  container=$(xcrun simctl get_app_container "$udid" dev.simee.research.iconlift data)
  if cp "$container/Documents/touches.log" "$out/probe-$stamp.touches.log" 2>/dev/null; then
    echo "touches: $out/probe-$stamp.touches.log"
  else
    echo "touches: none (the app wrote no touches.log)"
  fi
fi
echo "$test $status: $out/$which-$stamp.log"
[[ "$status" == passed ]]
