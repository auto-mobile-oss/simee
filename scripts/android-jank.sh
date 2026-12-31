#!/usr/bin/env bash
# Frame pacing of a booted Android device under steady UI motion: 10 app-drawer swipes up and
# down on the launcher, then the launcher's own frame stats (`dumpsys gfxinfo`), and the host CPU
# of the emulator process over the run when its PID is given. The same on emu and the stock
# emulator, so results compare. Run it on a settled device (a minute after boot).
#
#   scripts/android-jank.sh <serial> [emulator pid]   -> one key=value line
#
# ANDROID_JANK_ACTIVITY=package/activity scrolls that app instead of the launcher: it is started
# (its own first frames aren't counted), swiped the same way, and its frame stats are read.
#
# janky_pct is gfxinfo's "Janky frames" (frames that missed their deadline); p50/p90/p99 are its
# frame-time percentiles in ms; host_cpu_pct is the CPU time of the PID and its children (v0.6.0's emu
# ran QEMU as one) over the run's elapsed time, from /proc/uptime where the host has it
# (some hosts step their wall clock).
#
# A run that can't measure fails: it prints why on stderr and exits 1 (adb failing, no screen size,
# no "Total frames rendered" in gfxinfo), never a line with blank fields. A device that drew
# nothing is a real answer: exit 0 and `frames=0`. Callers record a failed run as `failed`.
set -uo pipefail
serial=${1:?usage: scripts/android-jank.sh <serial> [emulator pid]}
pid=${2:-}
pace=${ANDROID_JANK_PACE:-1} # seconds between swipes (2x after the home key); a test sets 0
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
adb() { "$sdk/platform-tools/adb" -s "$serial" "$@"; }
fail() {
  echo "android-jank.sh: $*" >&2
  exit 1
}
# adb_out ARGS...: adb's output; on failure prints why and exits (call it as `x=$(adb_out ...) || exit 1`).
adb_out() {
  local o rc=0
  o=$(adb "$@" 2>&1) || rc=$?
  [ "$rc" = 0 ] || fail "adb $serial $*: exit $rc: $(printf '%s' "$o" | tr -d '\r' | tail -1)"
  printf '%s\n' "$o"
}
activity=${ANDROID_JANK_ACTIVITY:-}
if [ -n "$activity" ]; then
  pkg=${activity%%/*}
else
  pkg=$(adb_out shell cmd package resolve-activity --brief -c android.intent.category.HOME -a android.intent.action.MAIN | tail -1 | tr -d '\r' | cut -d/ -f1) || exit 1
  [ -n "$pkg" ] || fail "no home package on $serial"
fi
size=$(adb_out shell wm size) || exit 1
read -r w h < <(printf '%s\n' "$size" | tail -1 | tr -d '\r' | sed 's/.*: //; s/x/ /')
case "${w:-}x${h:-}" in
  *[!0-9x]* | x* | *x) fail "can't read the screen size of $serial from: $(printf '%s' "$size" | tail -1)" ;;
  *) ;;
esac
cpu() {
  [ -n "$pid" ] || return 0
  ps -o time= -p "$pid" $(pgrep -P "$pid" | sed 's/^/-p /') |
    awk -F: '{ s += (NF == 3) ? $1*3600 + $2*60 + $3 : $1*60 + $2 } END { print s }'
}
now() { if [ -r /proc/uptime ]; then cut -d' ' -f1 /proc/uptime; else date +%s; fi; }
if [ -n "$activity" ]; then
  # `am start` answers 0 for an activity that doesn't exist, and says so in its text.
  started=$(adb_out shell am start -W -n "$activity") || exit 1
  case $started in *Error*) fail "can't start $activity on $serial: $(printf '%s' "$started" | tr -d '\r' | grep -m1 Error)" ;; *) ;; esac
else
  adb_out shell input keyevent KEYCODE_HOME >/dev/null || exit 1
fi
sleep "$((pace * 2))"
adb_out shell dumpsys gfxinfo "$pkg" reset >/dev/null || exit 1
c0=$(cpu); t0=$(now)
x=$((w / 2)); low=$((h * 85 / 100)); high=$((h * 25 / 100))
for _ in 1 2 3 4 5 6 7 8 9 10; do
  adb_out shell input swipe $x $low $x $high 250 >/dev/null || exit 1
  sleep "$pace"
  adb_out shell input swipe $x $high $x $low 250 >/dev/null || exit 1
  sleep "$pace"
done
c1=$(cpu); t1=$(now)
stats=$(adb_out shell dumpsys gfxinfo "$pkg") || exit 1
# Not through a pipe: `grep -q` leaves at the first match, and with pipefail a printf still writing then fails the check.
grep -q 'Total frames rendered' <<<"$stats" || fail "no 'Total frames rendered' in gfxinfo of $pkg on $serial"
field() { printf '%s\n' "$stats" | grep -m1 "$1" | sed -E "s/.*$1:? *//; s/ms.*//; s/ .*//"; }
janky=$(printf '%s\n' "$stats" | grep -m1 'Janky frames:' | sed -E 's/.*\(([0-9.]+)%\).*/\1/')
cpu_pct=$( [ -n "$pid" ] && awk -v a="$c0" -v b="$c1" -v t0="$t0" -v t1="$t1" 'BEGIN { printf "%.0f", (b - a) * 100 / (t1 - t0) }')
echo "screen=${w}x${h} frames=$(field 'Total frames rendered') janky_pct=$janky p50=$(field '50th percentile') p90=$(field '90th percentile') p99=$(field '99th percentile') host_cpu_pct=${cpu_pct:-}"
