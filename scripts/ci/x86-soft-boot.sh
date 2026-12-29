#!/usr/bin/env bash
# Boots an API 36 `default` x86_64 AVD twice on simee's own x86-64 CPU, with the AVD's default CPUs and memory:
#
#   scripts/ci/x86-soft-boot.sh <emu> <simee> <output dir>
#
# For a host without a usable /dev/kvm. `-create-avd` first makes the golden user data (one more boot) and the AVD is
# its clone. Each boot must reach `sys.boot_completed`, show a screenshot of the display's size that isn't one solid
# color, and take a tap. The first is stopped by `emu kill`; the second by two SIGINTs, the forced exit unless the
# stop is done before the second one (the report says which): code 130, whole lines in the `-logcat-output` file, and no advertisement left. The software mode workflow checked the
# same in QEMU until v0.6.0 (#5252). $ANDROID_HOME holds the image, platform-tools and the renderer. Every wait is bounded.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
emu=$(realpath "${1:?emu}") simee=$(realpath "${2:?simee}") out=${3:?output dir}
adb_bin=${ANDROID_HOME:?}/platform-tools/adb port=5554 avd=soft pid=
mkdir -p "$out"
unset EMU_X86_BOARD EMU_X86_CPU EMU_QEMU
fail() {
  echo "::error::$1"
  for log in "$out"/emu-*.log; do [ ! -s "$log" ] || tail -40 "$log"; done
  exit 1
}
# Only the emu this script started.
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT
adb() { timeout 60 "$adb_bin" -s "emulator-$port" "$@"; }

if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then fail "/dev/kvm is usable: this host isn't one without KVM"; fi
start=$SECONDS
timeout 900 "$emu" -create-avd "$avd" -sysdir system-images/android-36/default/x86_64 >"$out/create.log" 2>&1 || {
  cat "$out/create.log"
  fail "creating the AVD failed"
}
echo "the AVD and its golden user data took $((SECONDS - start)) s" | tee "$out/times.txt"
grep -E '^hw\.(cpu\.ncore|ramSize)' "${ANDROID_AVD_HOME:?}/$avd.avd/config.ini" | tee -a "$out/times.txt"
"$emu" -avd "$avd" -dry-run >"$out/dry-run.txt" || fail "-dry-run failed"
"$adb_bin" start-server

# boot <n> [emu option]...: to a picture and a tap; leaves the emulator's process in $pid.
boot() {
  local n=$1 log=$out/emu-$1.log start=$SECONDS drawn=
  shift
  # `-profile full`: CI is set, which would boot the lite profile, 540x960.
  "$emu" -avd "$avd" -port "$port" -no-audio -verbose -profile full "$@" >"$log" 2>&1 &
  pid=$!
  until [ "$(adb shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; do
    kill -0 "$pid" 2>/dev/null || fail "boot $n: emu exited before the boot completed"
    [ $((SECONDS - start)) -lt 600 ] || fail "boot $n: not completed in 600 s"
    sleep 1
  done
  echo "boot $n: sys.boot_completed after $((SECONDS - start)) s" | tee -a "$out/times.txt"
  grep -q "guest CPU is simee's own x86-64 CPU, not KVM" "$log" || fail "boot $n: not on simee's own CPU"
  # Until the launcher is up the picture is blank or says "Phone is starting...".
  until grep -qE "mCurrentFocus=.*[Ll]auncher" < <(adb shell dumpsys window 2>/dev/null); do
    kill -0 "$pid" 2>/dev/null || fail "boot $n: emu exited before the launcher was up"
    [ $((SECONDS - start)) -lt 720 ] || fail "boot $n: no launcher in 720 s"
    sleep 2
  done
  echo "boot $n: the launcher has the focus after $((SECONDS - start)) s" | tee -a "$out/times.txt"
  for _ in $(seq 60); do
    if timeout 30 "$simee" screenshot "$avd" "$out/screen-$n.png" >/dev/null 2>&1 &&
      python3 -I "$here/png-drawn.py" "$out/screen-$n.png" 20000; then
      drawn=1
      break
    fi
    sleep 2
  done
  [ -n "$drawn" ] || fail "boot $n: no picture"
  timeout 60 "$simee" tap "$avd" 360 600 || fail "boot $n: the tap failed"
}
# ended <what>: waits for the emulator, whose exit code it leaves in $rc.
ended() {
  for _ in $(seq 60); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 1
  done
  ! kill -0 "$pid" 2>/dev/null || fail "$1: emu is still running after 60 s"
  rc=0
  wait "$pid" || rc=$?
  pid=
}

boot 1
adb emu kill
ended "emu kill"
[ "$rc" = 0 ] || fail "emu kill: exit code $rc"

boot 2 -logcat-output "$out/logcat.txt"
ad=$HOME/Library/Caches/TemporaryItems/avd/running/pid_$pid.ini
[ -f "$ad" ] || fail "no advertisement at $ad"
kill -INT "$pid"
sleep 0.05
kill -INT "$pid" 2>/dev/null || true
ended "two SIGINTs"
[ "$rc" = 130 ] || fail "two SIGINTs: exit code $rc, not 130"
if grep -q "a second signal" "$out/emu-2.log"; then echo "the second SIGINT forced the exit"; else echo "the stop was done before the second SIGINT"; fi | tee -a "$out/times.txt"
[ ! -e "$ad" ] || fail "the advertisement outlived emu"
[ -s "$out/logcat.txt" ] || fail "-logcat-output wrote nothing"
[ -z "$(tail -c 1 "$out/logcat.txt")" ] || fail "-logcat-output ends inside a line"
echo "passed"
