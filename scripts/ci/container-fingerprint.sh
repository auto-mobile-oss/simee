#!/usr/bin/env bash
# Enrolls a finger on a device in a container (#210) in Android's own Settings, then checks at the lock screen that
# it opens the device and another finger doesn't. Usage: container-fingerprint.sh SIMEE SERIAL OUT
set -euo pipefail
usage="usage: container-fingerprint.sh SIMEE SERIAL OUT"
simee=${1:?$usage} s=${2:?$usage} out=${3:?$usage}
adb=${ANDROID_HOME:?}/platform-tools/adb pin=2580
ash() { timeout 30 "$adb" -s "$s" shell "$@" 2>&1 | tr -d '\r'; }
fail() {
  ash dumpsys fingerprint >"$out/fingerprint.txt" || true
  timeout 30 "$adb" -s "$s" logcat -d >"$out/fingerprint-log.txt" 2>&1 || true
  "$adb" -s "$s" exec-out 'screencap -p 2>/dev/null' >"$out/fingerprint.png" 2>/dev/null || true
  grep -iE 'fingerprint|biometric|keyguard' "$out/fingerprint-log.txt" | tail -60
  echo "::error::fingerprint: $1"
  exit 1
}
locked() { # true|false, within 10 s
  for _ in $(seq 20); do
    ash dumpsys window policy >"$out/policy.txt" || true
    grep -qE "^ *showing=$1\$" "$out/policy.txt" && return
    sleep 0.5
  done
  return 1
}
"$simee" screen-lock "$s" --pin "$pin" || fail "no screen lock"
"$simee" biometric "$s" enroll --pin "$pin" || fail "no finger enrolled"
ash input keyevent SLEEP
sleep 1
ash input keyevent WAKEUP
locked true || fail "the device isn't locked"
"$simee" biometric "$s" nomatch >/dev/null || fail "the wrong finger didn't reach the reader"
sleep 2
locked true || fail "a finger that isn't enrolled opens the device"
"$simee" biometric "$s" match >/dev/null || fail "the finger didn't reach the reader"
locked false || fail "the finger doesn't open the device"
"$simee" biometric "$s" unenroll --pin "$pin" || fail "the finger stays"
"$simee" screen-lock "$s" --none --old "$pin" || fail "the screen lock stays"
echo "an enrolled finger opens the device, another doesn't"
