#!/usr/bin/env bash
# Tests for scripts/automobile-gate.sh (#3346): a fake AutoMobile that calls adb and xcrun simctl
# gets 127 and both calls are logged; xcrun --find passes through; report groups and exits 1; a
# clean log exits 0.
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

[ "$fails" -eq 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
