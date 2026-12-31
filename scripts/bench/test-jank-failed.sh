#!/usr/bin/env bash
# Tests for a failed frame-pacing run (#3285), with a stub adb and no device: scripts/android-jank.sh
# prints why and exits non-zero where adb fails or gfxinfo has no frame count, and `frames=0` with
# exit 0 where the device drew nothing; bench_jank keeps that status and the reason in a log, and
# jank_field turns a failed run into `failed`, never a 0 or a blank.
#
#   scripts/bench/test-jank-failed.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-jank-failed.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
yes_if() { if "$@"; then echo ok; fi; }
no_if() { if ! "$@"; then echo ok; fi; }

# stub MODE: an SDK whose adb behaves as MODE (offline | zero | frames | nosize | timeout | noapp).
stub() {
  local sdk=$work/sdk-$1
  mkdir -p "$sdk/platform-tools"
  cat >"$sdk/platform-tools/adb" <<STUB
#!/usr/bin/env bash
mode=$1
shift 2 # -s SERIAL
[ "\$mode" != offline ] || { echo "error: device offline" >&2; exit 1; }
args="\$*"
case \$args in
  *"am start"*) [ "\$mode" != noapp ] || echo "Error: Activity class {com.example.app/.List} does not exist." ;;
  *resolve-activity*) echo "com.example.launcher/.Main" ;;
  "shell wm size") [ "\$mode" = nosize ] && echo "" || echo "Physical size: 720x1280" ;;
  *"gfxinfo"*reset) ;;
  *gfxinfo*)
    [ "\$mode" != nodump ] || { echo "No process found"; exit 0; }
    if [ "\$mode" = zero ]; then n=0; else n=100; fi
    echo "Total frames rendered: \$n"
    echo "Janky frames: 0 (0.00%)"
    echo "50th percentile: 5ms"
    echo "90th percentile: 9ms"
    echo "99th percentile: 12ms"
    # A real dump goes on for far more than a pipe holds.
    for _ in {1..4000}; do echo "  0x1234567 com.example.app/.List (visibility=0)"; done ;;
  *"input swipe"*) [ "\$mode" != timeout ] || sleep 30 ;;
esac
exit 0
STUB
  chmod +x "$sdk/platform-tools/adb"
  echo "$sdk"
}
jank() { # mode: runs android-jank.sh on the stub; stdout and stderr to $work/out and $work/err
  ANDROID_HOME=$(stub "$1") ANDROID_JANK_PACE=0 "$repo/scripts/android-jank.sh" emulator-5554 >"$work/out" 2>"$work/err"
}

check "an adb that fails exits non-zero" "$(no_if jank offline)"
jank offline
check "  and prints the reason" "$(yes_if grep -q 'device offline' "$work/err")"
check "  and prints no key=value line" "$(yes_if test ! -s "$work/out")"
check "no screen size exits non-zero" "$(no_if jank nosize)"
check "no frame count exits non-zero" "$(no_if jank nodump)"
jank nodump
check "  and says which" "$(yes_if grep -q 'Total frames rendered' "$work/err")"
check "0 frames is an answer: exit 0" "$(yes_if jank zero)"
check "  and prints frames=0" "$(yes_if grep -q ' frames=0 ' "$work/out")"
check "a normal run prints its frames" "$(jank frames && yes_if grep -q ' frames=100 .*p99=12' "$work/out")"

app() { ANDROID_JANK_ACTIVITY=com.example.app/.List jank "$1"; }
check "another app's frames are read" "$(app frames && yes_if grep -q ' frames=100 ' "$work/out")"
check "an app that isn't there exits non-zero, though am start answers 0" "$(no_if app noapp)"
check "  and says which" "$(yes_if grep -q 'com.example.app/.List' "$work/err")"

# The bench side.
# shellcheck disable=SC1091 # the script under test
. "$here/lib.sh"
BENCH_REPO=$repo
BENCH_SDK=$(stub offline)
log=$work/jank.log
line=$(bench_jank "$log" emulator-5554 2>/dev/null)
rc=$?
check "bench_jank keeps a failed run's status" "$([ "$rc" != 0 ] && echo ok)"
check "  and its reason in the log" "$(yes_if grep -q 'device offline' "$log")"
check "  and prints no line" "$([ -z "$line" ] && echo ok)"
check "jank_field of a failed run is failed" "$([ "$(jank_field frames "$line")" = failed ] && echo ok)"
check "  not a blank or 0 for any field" "$([ "$(jank_field janky_pct "$line")" = failed ] && [ "$(jank_field host_cpu_pct "$line")" = failed ] && echo ok)"
BENCH_SDK=$(stub zero)
line=$(ANDROID_JANK_PACE=0 bench_jank "$log" emulator-5554)
check "a run of 0 frames stays 0" "$([ "$(jank_field frames "$line")" = 0 ] && echo ok)"
BENCH_SDK=$(stub timeout)
start=$SECONDS
line=$(ANDROID_JANK_PACE=0 BENCH_CALL_TIMEOUT=1 bench_jank "$log" emulator-5554)
rc=$?
check "a timeout is a failed run, not a hang" "$([ "$rc" != 0 ] && [ $((SECONDS - start)) -lt 20 ] && [ "$(jank_field frames "$line")" = failed ] && echo ok)"

# software-profile.sh never sums a failed frame count.
check "software-profile.sh records failed without the awk sum" "$(yes_if grep -q 'frames" = failed' "$here/software-profile.sh")"
callers=("$here/software-profile.sh" "$here/android-frames.sh" "$here/linux-kvm.sh" "$here/renderers.sh")
for c in "${callers[@]}"; do
  check "$(basename "$c") runs it through bench_jank (stderr kept, status kept)" "$(yes_if grep -q 'bench_jank "' "$c")"
done
direct='[$]BENCH_REPO/scripts/android-jank.sh'
check "none calls it directly or pipes it into tail" "$(no_if grep -nE "$direct" "${callers[@]}")"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
