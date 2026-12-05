#!/usr/bin/env bash
# Tests for scripts/xcode-env.sh with fake Xcode trees and stub xcode-select and plutil (macOS
# only: the helper does nothing elsewhere). The helper reads /Applications, so it is run with the
# search roots swapped by a copy of the script whose `/Applications` is a temp dir.
#
#   scripts/test-xcode-env.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-xcode-env.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
unset DEVELOPER_DIR # a caller's pin would end every case early
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

# Stubs for uname (Darwin), xcode-select and plutil, and a copy of the helper pointed at them.
mkdir -p "$work/bin" "$work/Applications" "$work/home"
sed -e "s#/usr/bin/xcode-select#$work/bin/xcode-select#" -e "s#/usr/bin/plutil#$work/bin/plutil#" \
  -e "s#/Applications/Xcode\*#$work/Applications/Xcode*#" -e 's#uname -s#echo Darwin#' "$here/xcode-env.sh" |
  sed '$d' >"$work/xcode-env.sh" # drop the trailing call: each case calls simee_xcode_env itself
cat >"$work/bin/xcode-select" <<'STUB'
#!/usr/bin/env bash
[ -n "${FAKE_SELECTION:-}" ] && echo "$FAKE_SELECTION"
STUB
cat >"$work/bin/plutil" <<'STUB'
#!/usr/bin/env bash
# plutil -extract CFBundleShortVersionString raw <app>/Contents/version.plist
cat "$(dirname "$4")/../.version" 2>/dev/null || cat "${4%/version.plist}/.version" 2>/dev/null || exit 1
STUB
chmod +x "$work/bin/xcode-select" "$work/bin/plutil"

# app <name> <version> <layout: shared|legacy|none>
app() {
  local a="$work/Applications/$1" d
  mkdir -p "$a/Contents/Developer"
  printf '%s' "$2" >"$a/Contents/.version"
  case $3 in
    shared) d="$a/Contents/SharedFrameworks/SimulatorKit.framework" ;;
    legacy) d="$a/Contents/Developer/Library/PrivateFrameworks/SimulatorKit.framework" ;;
    *) return 0 ;;
  esac
  mkdir -p "$d" && : >"$d/SimulatorKit"
}
# run <selection>: prints DEVELOPER_DIR after the helper ran (empty: unchanged), minus the work dir.
run() {
  FAKE_SELECTION="$1" HOME="$work/home" bash -c '. "$1"; simee_xcode_env 2>/dev/null; printf %s "${DEVELOPER_DIR:-}"' bash "$work/xcode-env.sh" |
    sed "s#$work/##"
}
reset() { rm -rf "$work/Applications" && mkdir -p "$work/Applications"; }

# 1. A selection whose SimulatorKit is only under SharedFrameworks (Xcode 27) is kept, even with a newer Xcode installed.
reset
app Xcode-27.0.app 27.0 shared
app Xcode-27.2.0.app 27.2 shared
check "Xcode 27 selection (SharedFrameworks only) is kept" "$(is test "$(run "$work/Applications/Xcode-27.0.app/Contents/Developer")" = "")"
# 2. A pre-27 selection is kept too.
reset
app Xcode-26.app 26.0 legacy
app Xcode-27.2.0.app 27.2 shared
check "pre-27 selection is kept" "$(is test "$(run "$work/Applications/Xcode-26.app/Contents/Developer")" = "")"
# 3. A dangling selection falls back to the newest installed with SimulatorKit.
reset
app Xcode-26.app 26.6 legacy
app Xcode-27.2.0.app 27.2 shared
app Xcode-28.0.app 28.0 none
check "dangling selection picks the newest with SimulatorKit" \
  "$(is test "$(run "$work/Applications/Xcode.app/Contents/Developer")" = "Applications/Xcode-27.2.0.app/Contents/Developer")"
# 4. Command Line Tools selected (no SimulatorKit) falls back too; versions compare numerically.
reset
app Xcode-9.app 9.4.1 legacy
app Xcode-16.app 16.0 legacy
check "CLT selection falls back, 16 beats 9" \
  "$(is test "$(run /Library/Developer/CommandLineTools)" = "Applications/Xcode-16.app/Contents/Developer")"
# 5. Equal versions: the non-beta app wins, wherever it sorts.
reset
app Xcode-beta.app 27.2 shared
app Xcode.app 27.2 shared
check "equal versions prefer the non-beta app" \
  "$(is test "$(run "")" = "Applications/Xcode.app/Contents/Developer")"
reset
app Xcode-27.2.0.app 27.2 shared
app Xcode-27.2.1.app 27.2 shared
check "equal non-beta versions take the lexically smaller path" \
  "$(is test "$(run "")" = "Applications/Xcode-27.2.0.app/Contents/Developer")"
# 6. An explicit DEVELOPER_DIR is never replaced.
reset
app Xcode-27.2.0.app 27.2 shared
# shellcheck disable=SC2016 # the script text expands in the child shell
got=$(env DEVELOPER_DIR=/pinned FAKE_SELECTION="" HOME="$work/home" bash -c '. "$1"; simee_xcode_env 2>/dev/null; printf %s "$DEVELOPER_DIR"' bash "$work/xcode-env.sh")
check "an explicit DEVELOPER_DIR wins" "$(is test "$got" = /pinned)"
# 7. Version spelling: 27.2 and 27.2.0 are equal (so the lexically smaller path decides), and a
#    fourth part is dropped, as in sim_core::support::xcode_version.
reset
app Xcode-a.app 27.2 shared
app Xcode-b.app 27.2.0 shared
check "27.2 equals 27.2.0" "$(is test "$(run "")" = "Applications/Xcode-a.app/Contents/Developer")"
reset
app Xcode-a.app 27.2.0.1 shared
app Xcode-b.app 27.2 shared
check "a fourth version part is ignored" "$(is test "$(run "")" = "Applications/Xcode-a.app/Contents/Developer")"
reset
app Xcode-a.app 27.2 shared
app Xcode-b.app 27.2.1 shared
check "27.2.1 beats 27.2" "$(is test "$(run "")" = "Applications/Xcode-b.app/Contents/Developer")"
# 8. An unset HOME doesn't abort a `set -u` caller.
reset
app Xcode-27.2.0.app 27.2 shared
# shellcheck disable=SC2016 # the script text expands in the child shell
got=$(env -u HOME FAKE_SELECTION="" bash -c 'set -u; . "$1"; simee_xcode_env 2>/dev/null; printf %s "${DEVELOPER_DIR:-}"' bash "$work/xcode-env.sh" | sed "s#$work/##")
check "an unset HOME survives set -u" "$(is test "$got" = "Applications/Xcode-27.2.0.app/Contents/Developer")"
# 9. simee's pin (the state directory's xcode-pin) beats a working selection and a newer Xcode;
#    a pin that is gone or has no SimulatorKit is passed over, as sim_core::xcode does.
reset
app Xcode-26.6.app 26.6 legacy
app Xcode-27.2.0.app 27.2 shared
mkdir -p "$work/state" && printf '%s/\n' "$work/Applications/Xcode-26.6.app/Contents/Developer" >"$work/state/xcode-pin"
got=$(SIMEE_STATE_DIR="$work/state" run "$work/Applications/Xcode-27.2.0.app/Contents/Developer")
check "a pin beats a working selection and a newer Xcode" "$(is test "$got" = "Applications/Xcode-26.6.app/Contents/Developer")"
got=$(HOME="$work/home" SIMEE_STATE_DIR="" run "$work/Applications/Xcode-27.2.0.app/Contents/Developer")
check "no pin file: the selection is kept" "$(is test "$got" = "")"
printf '%s\n' "$work/Applications/Xcode-gone.app/Contents/Developer" >"$work/state/xcode-pin"
got=$(SIMEE_STATE_DIR="$work/state" run "$work/Applications/Xcode-27.2.0.app/Contents/Developer")
check "a missing pin is passed over" "$(is test "$got" = "")"
app Xcode-bare.app 28.0 none
printf '%s\n' "$work/Applications/Xcode-bare.app/Contents/Developer" >"$work/state/xcode-pin"
got=$(SIMEE_STATE_DIR="$work/state" run "$work/Applications/Xcode-27.2.0.app/Contents/Developer")
check "a pin without SimulatorKit is passed over" "$(is test "$got" = "")"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
