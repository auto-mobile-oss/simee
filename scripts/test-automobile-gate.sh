#!/usr/bin/env bash
# Tests for scripts/automobile-gate.sh (#3346): a fake AutoMobile that calls adb and xcrun simctl
# gets 127 and both calls are logged; xcrun --find passes through; report groups and exits 1; a
# clean log exits 0; the SDK's own adb is covered; record mode runs the real tools and is never
# clean; and a harness tool passes only when it ran and nothing escaped (#2489).
#
#   scripts/test-automobile-gate.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
gate=$here/automobile-gate.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-automobile-gate.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

# A real xcrun the shim can pass through to.
mkdir "$work/real"
printf '#!/bin/sh\necho "real xcrun $*"\n' >"$work/real/xcrun"
chmod +x "$work/real/xcrun"
export PATH="$work/real:$PATH"

cat >"$work/am.sh" <<'AM'
#!/usr/bin/env bash
adb shell getprop ro.build.version.sdk
echo "adb rc=$?"
xcrun simctl list devices
echo "simctl rc=$?"
AM

log=$work/gate.log
export SIMEE_GATE_LOG=$log
out=$(bash "$gate" run -- bash -c '
  adb shell getprop; a=$?
  xcrun simctl list; b=$?
  xcrun -sdk iphoneos devicectl list devices; c=$?
  echo "$a $b $c"' 2>"$work/err")
check "adb, simctl and devicectl calls get 127" "$(is [ "$out" = "127 127 127" ])"
check "the refusal names the gate" "$(is grep -q 'automobile gate' "$work/err")"
check "every call is logged" "$(is [ "$(wc -l <"$log")" -eq 3 ])"
check "the log has tool, argv, cwd and parent" "$(is python3 -I -c '
import json, sys
c = json.loads(open(sys.argv[1]).readline())
assert c["tool"] == "adb" and c["argv"] == ["shell", "getprop"] and c["cwd"] and "parent" in c
' "$log")"

# A fake AutoMobile script, as the issue describes.
: >"$log"
out=$(bash "$gate" run -- bash "$work/am.sh" 2>/dev/null)
check "fake AutoMobile sees 127 from adb" "$(is grep -q 'adb rc=127' <<<"$out")"
check "fake AutoMobile sees 127 from simctl" "$(is grep -q 'simctl rc=127' <<<"$out")"
check "both fake AutoMobile calls are logged" "$(is [ "$(wc -l <"$log")" -eq 2 ])"

# Pass-through.
: >"$log"
out=$(bash "$gate" run -- xcrun --find clang 2>/dev/null)
check "xcrun --find clang passes through" "$(is [ "$out" = "real xcrun --find clang" ])"
check "a pass-through call isn't logged" "$(is [ ! -s "$log" ])"

# Odd characters stay valid JSON.
: >"$log"
bash "$gate" run -- adb 'a"b\c' $'tab\there' >/dev/null 2>&1
check "quotes, backslashes and tabs are escaped" "$(is python3 -I -c '
import json, sys
c = json.loads(open(sys.argv[1]).readline())
assert c["argv"] == ["a\"b\\c", "tab\there"], c
' "$log")"

# report
: >"$log"
bash "$gate" run -- bash -c 'adb -s emulator-5554 shell id; adb shell ls; xcrun simctl list; xcrun simctl boot x' >/dev/null 2>&1
rep=$(bash "$gate" report "$log" 2>&1)
rc=$?
check "report exits 1 with escapes" "$(is [ "$rc" -eq 1 ])"
check "report groups adb shell" "$(is grep -q '^adb shell: 2' <<<"$rep")"
check "report groups xcrun simctl calls" "$(is grep -q '^xcrun simctl: 2' <<<"$rep")"
: >"$log"
rep=$(bash "$gate" report "$log" 2>&1)
rc=$?
check "a clean log exits 0" "$(is [ "$rc" -eq 0 ])"
bash "$gate" report "$work/none" >/dev/null 2>&1
rc=$?
check "a missing log exits 2" "$(is [ "$rc" -eq 2 ])"

# --gate on the harnesses: the block is cut out of the real script and run as its own program.
# The harness's own adb (ADB, what install_fixtures uses) must be the real one, not the shim.
mkdir "$work/bin"
printf '#!/bin/sh\necho real adb\n' >"$work/bin/adb"
chmod +x "$work/bin/adb"
for h in automobile-harness-android.sh automobile-harness.sh; do
  {
    echo '#!/usr/bin/env bash'
    echo 'set -euo pipefail'
    sed -n '/^# --gate:/,/^fi$/p' "$here/$h"
    # shellcheck disable=SC2016 # the line is written into the mini script, which expands it
    echo 'echo "ADB=${ADB:-unset}"'
    echo 'adb shell id'
  } >"$work/mini-$h"
  chmod +x "$work/mini-$h"
  # The block finds the gate next to $0.
  cp -R "$here/automobile-gate" "$here/automobile-gate.sh" "$work/"
  : >"$log"
  out=$(PATH="$work/bin:$PATH" bash "$work/mini-$h" --gate 2>&1)
  rc=$?
  check "$h --gate fails on the escaped adb call" "$(is [ "$rc" -eq 1 ])"
  if [ "$h" = automobile-harness-android.sh ]; then
    check "$h --gate exports the real adb as ADB" "$(is grep -q "ADB=$work/bin/adb" <<<"$out")"
  fi
  check "$h --gate reports the escape" "$(is grep -q 'escaped call' <<<"$out")"
done
unset SIMEE_GATE_LOG
export SIMEE_GATE_LOG=$log

# The iOS harness's install_fixtures (#2488), cut out of the script and run with a fake simee.
{
  echo 'set -euo pipefail'
  sed -n '/^install_fixtures() {$/,/^}$/p' "$here/automobile-harness.sh"
  echo 'install_fixtures'
} >"$work/fixtures.sh"
mkdir -p "$work/apps/Playground.app" "$work/apps/FilesFixture.app" "$work/apps/Broken.app" "$work/none"
# shellcheck disable=SC2016 # the fake expands it
printf '#!/bin/sh\ncase "$3" in *Broken*) exit 1 ;; esac\necho "$SIMEE_IN_PROCESS $*" >>"$FAKE_SIMEE_LOG"\n' >"$work/fake-simee"
chmod +x "$work/fake-simee"
fixtures() { env repo="$work" udid=UDID SIMEE="$work/fake-simee" FAKE_SIMEE_LOG="$work/simee.log" "$@" bash "$work/fixtures.sh" 2>&1; }
out=$(fixtures SIMEE_IOS_FIXTURES_DIR="$work/apps")
check "the iOS harness installs every fixture app with simee, in its own process" \
  "$(is [ "$(sort "$work/simee.log")" = "1 install UDID $work/apps/FilesFixture.app
1 install UDID $work/apps/Playground.app" ])"
check "an app that doesn't install is a note" "$(is grep -qx 'note: Broken.app did not install on UDID' <<<"$out")"
out=$(fixtures SIMEE_IOS_FIXTURES_DIR="$work/apps" HARNESS_FIXTURES='^Files')
check "HARNESS_FIXTURES picks the apps" "$(is [ "$out" = 'fixture: installed FilesFixture.app' ])"
out=$(fixtures SIMEE_IOS_FIXTURES_DIR="$work/none")
rc=$?
check "no fixture apps built is a note, not a failure" "$(is grep -q '^note: no fixture apps matching' <<<"$out")"
check "no fixture apps built exits 0" "$(is [ "$rc" -eq 0 ])"

# AutoMobile runs $ANDROID_HOME/platform-tools/adb before it looks at PATH: that adb is the shim
# too, and the rest of the SDK is the real one.
mkdir -p "$work/sdk/platform-tools" "$work/sdk/emulator"
printf '#!/bin/sh\necho "real adb $*"\n' >"$work/sdk/platform-tools/adb"
printf '#!/bin/sh\necho "real fastboot"\n' >"$work/sdk/platform-tools/fastboot"
chmod +x "$work/sdk/platform-tools/adb" "$work/sdk/platform-tools/fastboot"
: >"$log"
# shellcheck disable=SC2016 # expanded inside the gate
out=$(ANDROID_HOME=$work/sdk bash "$gate" run -- bash -c '
  "$ANDROID_HOME/platform-tools/adb" devices; echo "rc=$?"
  "$ANDROID_SDK_ROOT/platform-tools/adb" version; echo "rc=$?"
  "$ANDROID_HOME/platform-tools/fastboot"; [ -d "$ANDROID_HOME/emulator" ] && echo emulator' 2>/dev/null)
check "the SDK's own adb is refused too" "$(is [ "$(grep -c 'rc=127' <<<"$out")" -eq 2 ])"
check "both SDK adb calls are logged" "$(is [ "$(wc -l <"$log")" -eq 2 ])"
check "the rest of the SDK is the real one" "$(is [ "$(grep -cE 'real fastboot|^emulator$' <<<"$out")" -eq 2 ])"

# --record runs the real tool, logs the call, names the step, and is still not clean.
: >"$log"
# shellcheck disable=SC2016 # expanded inside the gate
out=$(ANDROID_HOME=$work/sdk ADB='' bash "$gate" run --record -- bash -c '
  printf %s "observe" >"$SIMEE_GATE_STEP_FILE"
  adb shell dumpsys window; xcrun simctl list
  printf %s "(idle)" >"$SIMEE_GATE_STEP_FILE"
  xcrun simctl list' 2>/dev/null)
printf '%s\n' '{"tool":"adb","argv":["-s","e","emu","avd","name"],"step":"(idle)"}' \
  '{"tool":"adb","argv":["-s","e","emu","sensor","set","light","1"],"step":"setSensor"}' >"$work/emu.log"
rep=$(bash "$gate" by-tool "$work/emu.log")
check "a console command isn't taken for polling" "$(is grep -qx $'setSensor\tadb emu sensor\t1\tno' <<<"$rep")"
check "record mode runs the real adb and xcrun" "$(is [ "$(grep -cE '^real (adb shell dumpsys window|xcrun simctl list)$' <<<"$out")" -eq 3 ])"
check "record mode logs every call" "$(is [ "$(wc -l <"$log")" -eq 3 ])"
rep=$(bash "$gate" by-tool "$log")
check "by-tool names the tool and the call" "$(is grep -qx $'observe\tadb shell dumpsys window\t1\tno' <<<"$rep")"
check "by-tool marks what also runs idle" "$(is grep -qx $'observe\txcrun simctl list\t1\tyes' <<<"$rep")"
bash "$gate" report "$log" >/dev/null 2>&1
rc=$?
check "a recorded run is not clean" "$(is [ "$rc" -eq 1 ])"

# AutoMobile starts its iOS runner with an xcodebuild test action; other xcodebuild calls pass.
printf '#!/bin/sh\necho "real xcodebuild $*"\n' >"$work/real/xcodebuild"
chmod +x "$work/real/xcodebuild"
: >"$log"
out=$(bash "$gate" run -- bash -c 'xcodebuild -version; xcodebuild test-without-building -xctestrun x; echo "rc=$?"
  xcrun xcodebuild test -scheme y; echo "rc=$?"' 2>/dev/null)
check "xcodebuild -version passes through" "$(is grep -qx 'real xcodebuild -version' <<<"$out")"
check "xcodebuild test actions are refused" "$(is [ "$(grep -c 'rc=127' <<<"$out")" -eq 2 ])"
check "xcodebuild test actions are logged" "$(is [ "$(grep -c '"tool":"xcodebuild"' "$log")" -eq 2 ])"

# simee's own stock path may use the real tools: a caller whose program is named simee is let
# through, unrecorded. A copy of bash stands in for it.
cp "$(command -v bash)" "$work/simee"
: >"$log"
out=$(ANDROID_HOME=$work/sdk ADB='' bash "$gate" run -- "$work/simee" -c 'adb shell id; xcrun simctl list; :' 2>/dev/null)
if [ -n "$out" ]; then
  check "simee's own adb and simctl calls run" "$(is [ "$(grep -c '^real ' <<<"$out")" -eq 2 ])"
  check "simee's own calls are not recorded" "$(is [ ! -s "$log" ])"
  # --simee turns that around, and hands simee the shim it would otherwise pass by (/usr/bin/xcrun).
  # shellcheck disable=SC2016 # expanded inside the gate
  out=$(ANDROID_HOME=$work/sdk ADB='' bash "$gate" run --simee -- "$work/simee" -c 'adb shell id; echo "rc=$?"; "$SIMEE_XCRUN" simctl list; echo "rc=$?"' 2>/dev/null)
  check "--simee refuses simee's own calls" "$(is [ "$(grep -c '^rc=127$' <<<"$out")" -eq 2 ])"
  check "--simee records simee's own calls" "$(is [ "$(wc -l <"$log")" -eq 2 ])"
else
  echo "skip simee's own calls: the copied bash does not run here"
fi

# A tool's result (scripts/automobile-tool-run.sh).
# shellcheck source=automobile-tool-run.sh
. "$here/automobile-tool-run.sh"
check "a clean call passes" "$(is [ "$(am_tool_verdict 0 0 deny)" = pass ])"
check "a call that escaped never passes" "$(is [ "$(am_tool_verdict 0 1 deny)" = escaped ])"
check "a failed call fails, escaped or not" "$(is [ "$(am_tool_verdict 1 1)$(am_tool_verdict 1 0)" = failfail ])"
check "record mode has no passes" "$(is [ "$(am_tool_verdict 0 0 record)" = "session only" ])"
# The runner itself, with an AutoMobile that reaches for adb in one tool and leaves a call running
# in another.
log=$work/run
mkdir "$log"
am() {
  case $3 in
    clean) ;;
    late) (sleep 0.3 && echo '{}' >>"$SIMEE_GATE_LOG") & ;;
    broken) return 1 ;;
    *) echo '{}' >>"$SIMEE_GATE_LOG" ;;
  esac
}
export SIMEE_GATE_LOG=$work/run-gate.log
: >"$SIMEE_GATE_LOG"
am_coverage_start
am_run_tools s clean uses late "broken --x 1" >/dev/null
check "each tool's result is in the coverage" "$(is [ "$(cut -f1,2 "$log/coverage.tsv" | tr '\t\n' '= ')" = "tool=result clean=pass uses=escaped late=escaped broken --x 1=fail " ])"
check "a run with an escape does not succeed" "$(if am_coverage_end >/dev/null; then echo no; else echo ok; fi)"
am_coverage_start
am_run_tools "" clean uses >/dev/null
check "no session: every tool is not run" "$(is [ "$(grep -c $'\tnot run\t' "$log/coverage.tsv")" -eq 2 ])"
check "a run where nothing ran does not succeed" "$(if am_coverage_end >/dev/null; then echo no; else echo ok; fi)"
unset SIMEE_GATE_LOG

# A stale frame gets one observe and one more call; nothing else gets either.
am() {
  echo "$3" >>"$work/calls"
  case $3 in
    observe) return 0 ;;
    settles) [ "$(grep -c settles "$work/calls")" -gt 1 ] && return 0 ;;
    indeterminate) echo "Tap outcome is indeterminate" && return 1 ;;
    *) ;;
  esac
  echo "Failed to tap: Stale frame context for input/tap; observe a fresh frame before retrying"
  return 1
}
# stale_run <tool>: its result, then every call that was made.
stale_run() {
  : >"$work/calls"
  am_coverage_start
  am_run_tools s "$1" >"$work/line"
  echo "$(sed 1d "$log/coverage.tsv" | cut -f2): $(tr '\n' ' ' <"$work/calls")"
}
check "a stale frame is observed and tried once more" "$(is [ "$(stale_run settles)" = "pass: settles observe settles " ])"
check "a second try shows in the tool's line" "$(is grep -q 'again after a stale frame$' "$work/line")"
check "a frame that is stale again fails" "$(is [ "$(stale_run stale)" = "fail: stale observe stale " ])"
check "another failure is not tried again" "$(is [ "$(stale_run indeterminate)" = "fail: indeterminate " ])"

[ "$fails" -eq 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
