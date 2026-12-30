#!/usr/bin/env bash
# scripts/capture-fixture.py with a fake adb: serials, emails, account names and host paths are
# removed from the saved files, a scrubbed JSON file still parses, the record names the device,
# OS, commands and date, and scripts/check-fixture-provenance.py fails a fixture directory without
# a record and a baseline line that is no longer needed (#4111).
set -euo pipefail
command -v python3 >/dev/null 2>&1 || {
  echo "test-capture-fixture: skipped: python3 not installed"
  exit 0
}
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
fail() {
  echo "test-capture-fixture: $*" >&2
  exit 1
}

# A fake adb: `-s SERIAL shell CMD`.
cat >"$tmp/adb" <<'FAKE'
#!/usr/bin/env bash
[[ $1 == -s ]] || exit 2
shift 2
[[ $1 == shell ]] || exit 2
shift
case "$*" in
  "getprop ro.serialno") echo R58M12ABCDE ;;
  "getprop ro.boot.serialno") echo R58M12ABCDE ;;
  "getprop ro.product.model") echo "Pixel 8" ;;
  "getprop ro.build.version.release") echo 15 ;;
  "getprop ro.build.version.sdk") echo 35 ;;
  "dumpsys account")
    echo "Account {name=jane.doe@gmail.com, type=com.google}"
    echo "Account {name=jdoe, type=com.example}"
    echo "serial: R58M12ABCDE"
    echo "[ro.serialno]: [R58M12ABCDE]"
    echo "cache at /Users/jane/Library/x and /home/jdoe/.cache and C:\\Users\\jane\\AppData"
    echo "package com.foo mode=0 keep this line"
    ;;
  "cmd json") echo '{"serial":"R58M12ABCDE","owner":"jane.doe@gmail.com","dir":"/Users/jane/w","n":1}' ;;
  *) exit 3 ;;
esac
FAKE
chmod +x "$tmp/adb"

dest="$tmp/repo/crates/x/testdata/acct"
mkdir -p "$tmp/repo"
python3 -I "$here/capture-fixture.py" --adb "$tmp/adb" --device emulator-5554 --dest "$dest" \
  --date 2026-12-13 -- "dumpsys account" "cmd json" >/dev/null ||
  fail "capture failed"

for leak in R58M12ABCDE jane jdoe gmail; do
  if grep -rqi "$leak" "$dest"; then
    grep -rni "$leak" "$dest" >&2
    fail "$leak survived scrubbing"
  fi
done
grep -q "keep this line" "$dest/dumpsys-account.txt" || fail "an ordinary line was changed"
grep -q "SERIAL0000" "$dest/dumpsys-account.txt" || fail "no serial placeholder"
python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); assert d["n"]==1 and d["serial"]=="SERIAL0000", d' \
  "$dest/cmd-json.json" || fail "scrubbed JSON does not parse or lost its fields"
for want in '"provenance": "captured"' 'Pixel 8' 'Android 15 (API 35)' 'dumpsys account' '2026-12-13'; do
  grep -qF "$want" "$dest/provenance.jsonc" || fail "provenance.jsonc lacks $want"
done

# --scrub filters stdin and catches a serial it was not told about.
out=$(printf '[ro.serialno]: [ZX1Y2W3V4U]\nserialno=QQ99ZZ88\nok 1234567\n' | python3 -I "$here/capture-fixture.py" --scrub)
grep -q 'ZX1Y2W3V4U\|QQ99ZZ88' <<<"$out" && fail "an unknown serial survived --scrub: $out"
grep -q 'ok 1234567' <<<"$out" || fail "--scrub changed an ordinary line"

# What it removes and what it leaves (#4135 review).
scrubbed() { printf '%s\n' "$1" | python3 -I "$here/capture-fixture.py" --scrub; }
expect() { # input, wanted output
  local got
  got=$(scrubbed "$1")
  [[ $got == "$2" ]] || fail "scrub of [$1] gave [$got], wanted [$2]"
}
expect 'serial number: R58M12ABCDE' 'serial number: SERIAL0000'
expect 'kernel: serial console enabled' 'kernel: serial console enabled'
expect 'https://api.example.com/v1/users/42/profile' 'https://api.example.com/v1/users/42/profile'
expect 'at /Users/Jane Doe/Library/x' 'at /Users/user/Library/x'
expect 'dir /home/jdoe and /Users/amy/z' 'dir /home/user and /Users/user/z'
expect 'C:\Users\Jane Doe\AppData' 'C:\Users\user\AppData'
expect 'Account {name=Jane Doe, type=com.google}' 'Account {name=account0, type=com.google}'
expect 'udid 00008110-001A2B3C4D5E801E' 'udid 00000000-0000000000000000'
expect 'id 123e4567-e89b-12d3-a456-426614174000' 'id 00000000-0000-0000-0000-000000000000'
expect 'android_id=9774d56d682e549c' 'android_id=0000000000000000'

# A command that fails stops the capture before any file is written.
python3 -I "$here/capture-fixture.py" --adb "$tmp/adb" --device emulator-5554 --dest "$tmp/none" -- "nope" \
  >/dev/null 2>&1 && fail "a failing command passed"
[[ ! -e $tmp/none ]] || fail "a failed capture wrote files"

# The check, on a git tree.
git -C "$tmp/repo" init -q
mkdir -p "$tmp/repo/scripts"
: >"$tmp/repo/scripts/check-fixture-provenance-baseline.txt"
check() { SIMEE_PROV_ROOT="$tmp/repo" python3 -I "$here/check-fixture-provenance.py" 2>&1; }
check >/dev/null || fail "a captured directory failed the check"
mkdir -p "$tmp/repo/crates/x/testdata/bare"
echo hand-written >"$tmp/repo/crates/x/testdata/bare/a.txt"
out=$(check) && fail "a directory with no record passed"
grep -q "testdata/bare: no provenance.jsonc" <<<"$out" || fail "wrong message: $out"
echo crates/x/testdata/bare >"$tmp/repo/scripts/check-fixture-provenance-baseline.txt"
check >/dev/null || fail "a baselined directory failed"
cp "$dest/provenance.jsonc" "$tmp/repo/crates/x/testdata/bare/"
out=$(check) && fail "a stale baseline line passed"
grep -q "delete it from" <<<"$out" || fail "wrong stale message: $out"
: >"$tmp/repo/scripts/check-fixture-provenance-baseline.txt"
check >/dev/null || fail "a covered directory failed"
# A record above a subdirectory covers it.
mkdir -p "$tmp/repo/crates/x/testdata/acct/sub"
echo y >"$tmp/repo/crates/x/testdata/acct/sub/b.txt"
check >/dev/null || fail "a subdirectory under a record failed"
echo "test-capture-fixture: ok"
