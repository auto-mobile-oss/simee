#!/usr/bin/env bash
# Tests for scripts/ios-safe-areas.sh (#1582) against a stub simee, xcrun and sleep, so it runs
# on any host: every orientation read exits 0, and an orientation the probe never reports prints
# its "no reading" line and exits nonzero, after the simulator it made is deleted.
#
#   scripts/test-ios-safe-areas.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-ios-safe-areas.XXXXXX")
trap 'rm -rf "$work"' EXIT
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

mkdir -p "$work/bin" "$work/container/Documents" "$work/app"
# The probe's log: `rotate` appends the orientation's reading unless $SKIP names it.
cat >"$work/bin/simee" <<'SH'
#!/usr/bin/env bash
echo "$*" >>"$WORK/calls"
case $1 in
  create) echo FAKE-UDID ;;
  rotate)
    [ "$4" = "${SKIP:-}" ] ||
      printf '{"orientation":"%s","insets":[0,0,0,0]}\n' "$4" \
        >>"$WORK/container/Documents/safe-area.jsonl"
    ;;
  *) ;;
esac
SH
cat >"$work/bin/xcrun" <<'SH'
#!/usr/bin/env bash
echo "$WORK/container"
SH
printf '#!/usr/bin/env bash\n' >"$work/bin/sleep"
chmod +x "$work/bin/simee" "$work/bin/xcrun" "$work/bin/sleep"

run() { # SKIP value; writes out, err, status
  rm -f "$work/calls" "$work/container/Documents/safe-area.jsonl"
  WORK=$work SKIP=$1 SIMEE=$work/bin/simee SAFE_AREA_APP=$work/app DEVELOPER_DIR=/nonexistent \
    PATH="$work/bin:$PATH" bash "$here/ios-safe-areas.sh" iPhone-17 iOS-26-5 "$work/set" \
    >"$work/out" 2>"$work/err"
  status=$?
}

run ""
check "every orientation read exits 0" "$(is test "$status" -eq 0)"
check "one line per orientation" "$(is test "$(wc -l <"$work/out")" -eq 4)"
check "no line says no reading" "$(is test "$(grep -c 'no reading' "$work/out")" -eq 0)"

run landscape-left
check "a missing orientation exits nonzero" "$(is test "$status" -ne 0)"
check "the missing orientation's line says no reading" \
  "$(is grep -q '"orientation":"landscape-left","error":"no reading"' "$work/out")"
check "the other orientations are still read" "$(is test "$(wc -l <"$work/out")" -eq 4)"
check "stderr names the missing orientation" \
  "$(is grep -q 'no reading.*landscape-left' "$work/err")"
check "the simulator it made is deleted" "$(is grep -q '^delete FAKE-UDID' "$work/calls")"

if [ "$fails" -eq 0 ]; then
  echo "test-ios-safe-areas: all passed"
else
  echo "test-ios-safe-areas: $fails failed"
  exit 1
fi
