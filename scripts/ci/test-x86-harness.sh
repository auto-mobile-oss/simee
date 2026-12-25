#!/usr/bin/env bash
# Tests for x86-harness.sh (#4823) with a stub emu, simee and adb: a device adb still calls offline after
# the boot is reported with adb's list, its server log and what a reconnect did, and fails the job with a
# row for the summary (#5275).
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-x86-harness.XXXXXX")
trap 'rm -rf "${work:?}"' EXIT
fails=0
check() {
  if "${@:2}"; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
mkdir -p "$work"/{bin,am,tmp,avd,sdk/platform-tools}
# The boot "completes" at once; then it runs until x86-harness.sh ends it.
cat >"$work/emu" <<'STUB'
#!/usr/bin/env bash
[ "$1" = -avd ] || exit 0
echo "boot completed in 12.5 s"
exec /bin/sleep 60
STUB
cat >"$work/simee" <<'STUB'
#!/usr/bin/env bash
mkdir -p "$ANDROID_AVD_HOME/$2.avd"
echo 'hw.ramSize=1536' >"$ANDROID_AVD_HOME/$2.avd/config.ini"
STUB
# Offline for good. `get-state` then fails, as the real one does.
cat >"$work/sdk/platform-tools/adb" <<'STUB'
#!/usr/bin/env bash
echo "$*" >>"$ADB_CALLS"
case "$*" in
  *get-state)
    echo "error: device offline" >&2
    exit 1
    ;;
  "devices -l") printf 'List of devices attached\nemulator-5554 offline\n' ;;
esac
STUB
printf '#!/usr/bin/env bash\nexec /bin/sleep 0.02\n' >"$work/bin/sleep"
chmod +x "$work/emu" "$work/simee" "$work/sdk/platform-tools/adb" "$work/bin/sleep"
echo "the server's log" >"$work/tmp/adb.$(id -u).log"

got=0
env PATH="$work/bin:$PATH" TMPDIR="$work/tmp" ANDROID_HOME="$work/sdk" ANDROID_AVD_HOME="$work/avd" ADB_CALLS="$work/calls" \
  bash "$here/x86-harness.sh" "$work/emu" "$work/simee" watch "$work/am" "$work/out" >"$work/log" 2>&1 || got=$?
check "an offline device fails the job" [ "$got" = 1 ]
check "it says so as an error" grep -q '^::error::watch: adb has no device .*: error: device offline; after adb reconnect offline: error: device offline' "$work/log"
check "it tried a reconnect" grep -qx 'reconnect offline' "$work/calls"
check "it kept adb's list" grep -q 'emulator-5554 offline' "$work/out/adb-devices.txt"
check "it kept the server's log" grep -q "the server's log" "$work/out/adb-server.log"
check "it left the summary's row" grep -q "^watch$(printf '\t')native$(printf '\t')12.5$(printf '\t').*adb has no device" "$work/out/result.tsv"
[ "$fails" -eq 0 ] || cat "$work/log"
[ "$fails" -eq 0 ] && echo "all passed"
exit "$fails"
