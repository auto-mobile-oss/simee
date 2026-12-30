#!/usr/bin/env bash
# Tests for xcode-xip.sh over stand-ins for pkgutil, xip, xcodes and simee's reader: no Xcode, no build.
#
#   scripts/bench/test-xcode-xip.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-xcode-xip.XXXXXX")
work=$(cd "$work" && pwd -P)
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, command...
  local what=$1
  shift
  if "$@"; then echo "ok   $what"; else
    echo "FAIL $what"
    fails=$((fails + 1))
  fi
}
has() { grep -qF -- "$1" <<<"$out"; }
hasnt() { ! has "$1"; }
empty() { [ -z "$(ls -A "$1")" ]; }
no_process() { ! kill -0 "$1" 2>/dev/null; }

if [ "$(uname -s)" != Darwin ]; then
  out=$("$here/xcode-xip.sh" "$work/x.xip" 2>&1)
  check "another host is skipped" [ $? = 3 ]
  exit "$fails"
fi

mkdir -p "$work/bin" "$work/space" "$work/downloads" "$work/away"
xip="$work/downloads/Xcode_27.2.xip"
echo 'xar!an archive' >"$xip"
before=$(shasum "$xip")
export FAKE_CALLS="$work/calls" FAKE_AWAY="$work/away"
# What an expansion leaves: a folder in it is read-only, as in Xcode.
cat >"$work/bin/app" <<'S'
#!/usr/bin/env bash
mkdir -p "$1/Contents/sealed" && echo x >"$1/Contents/sealed/f" && chmod 555 "$1/Contents/sealed"
S
cat >"$work/bin/pkgutil" <<'S'
#!/usr/bin/env bash
echo "pkgutil $*" >>"$FAKE_CALLS"
S
cat >"$work/bin/native" <<'S'
#!/usr/bin/env bash
echo "native $*" >>"$FAKE_CALLS"
mkdir "$2" && "$(dirname "$0")/app" "$2/Xcode.app" && echo "checked_s=0.10 expanded_s=0.25 files=1 bytes=2"
S
cat >"$work/bin/xip" <<'S'
#!/usr/bin/env bash
echo "xip $*" >>"$FAKE_CALLS"
[ -z "${FAKE_XIP_SLOW:-}" ] || { echo $$ >"$FAKE_AWAY/stock.pid"; sleep 3; }
"$(dirname "$0")/app" "$PWD/Xcode.app"
echo ended >>"$FAKE_CALLS"
S
cat >"$work/bin/xcodes" <<'S'
#!/usr/bin/env bash
in=$4 to=$6
# The calls file is out of the sandbox's reach: printed, for a failure's log.
echo "xcodes $*"
case ${FAKE_XCODES:-} in
  asks) echo "Apple ID:"; read -r id && echo "got $id"; exit 1 ;;
  tty) (: </dev/tty) 2>/dev/null && echo "has a terminal"; echo "no terminal"; exit 1 ;;
  escapes) echo x >"$FAKE_AWAY/trash" || echo "kept in"; exit 1 ;;
  slow) sleep 300 & echo "$!" >"$TMPDIR/../../child"; wait ;;
esac
"$(dirname "$0")/app" "$(dirname "$in")/Xcode.app" && mv "$(dirname "$in")/Xcode.app" "$to/Xcode-27.2.0.app" && rm "$in"
sleep 1
S
chmod +x "$work/bin/"*
bench() {
  : >"$FAKE_CALLS"
  out=$(XCODE_XIP_STOCK="$work/bin/xip" XCODE_XIP_PKGUTIL="$work/bin/pkgutil" "$here/xcode-xip.sh" "$xip" --native "$work/bin/native" \
    --xcodes "$work/bin/xcodes" --work "$work/space" --out "$work/out" --no-quiet-gate "$@" 2>&1)
  code=$?
}
cleaned() {
  check "$1: nothing is left in the work folder" empty "$work/space"
  check "$1: the .xip is as it was" [ "$(shasum "$xip")" = "$before" ]
}

bench --rounds 3
check "a run ends well" [ "$code" = 0 ]
cleaned "a run"
rounds=$(grep -o 'round [0-9] [a-z]* whole' <<<"$out" | awk '{ print $2 $3 }' | tr '\n' ' ')
check "each round starts with the next arm (got $rounds)" \
  [ "$rounds" = "1native 1stock 1xcodes 2stock 2xcodes 2native 3xcodes 3native 3stock " ]
check "no tool was given the .xip itself" [ "$(grep -cF "$work/downloads" "$FAKE_CALLS")" = 0 ]
check "native checks the signature first" [ "$(grep -cE '^(pkgutil --check-signature|native) ' "$FAKE_CALLS")" = 6 ]
check "the reader's own time is taken" has "native expansion alone, s=0.25"
check "stock's expansion alone isn't claimed" hasnt "stock expansion alone"
alone=$(sed -n 's/.*xcodes expansion alone, s=//p' <<<"$out" | head -1)
all=$(sed -n 's/.*xcodes whole command, s=//p' <<<"$out" | head -1)
check "xcodes' checks aren't in its expansion ($alone of $all s)" awk -v a="$alone" -v b="$all" 'BEGIN { exit !(a > 0 && a + 0.7 < b) }'
check "the size is taken" has "stock app on disk, MB="
check "the same app raises no warning" hasnt WARNING

for how in "asks|Apple ID" "tty|no terminal" "escapes|Operation not permitted"; do
  export FAKE_XCODES=${how%%|*}
  bench --quick
  check "xcodes that $FAKE_XCODES fails its arm" has "xcodes whole command, s=failed"
  check "xcodes that $FAKE_XCODES says so" has "${how#*|}"
  check "xcodes that $FAKE_XCODES leaves the others measured" has "stock whole command, s="
  cleaned "xcodes that $FAKE_XCODES"
done
check "nothing was written outside the run's folder" [ ! -e "$work/away/trash" ]
FAKE_XCODES=slow bench --quick --arms xcodes --limit 2
check "an arm over its limit is stopped" has "stopped after 2 s"
cleaned "an arm over its limit"
unset FAKE_XCODES

# interrupted ARM: ends a run once the arm's stand-in has said it is at work.
interrupted() {
  local pid i
  : >"$FAKE_CALLS"
  XCODE_XIP_STOCK="$work/bin/xip" "$here/xcode-xip.sh" "$xip" --arms "$1" --xcodes "$work/bin/xcodes" --work "$work/space" \
    --out "$work/out" --no-quiet-gate --quick >"$work/interrupted.log" 2>&1 &
  pid=$!
  for ((i = 0; i < 300; i++)); do
    tool=$(cat "$work"/space/*/1-"$1"/child "$work/away/$1.pid" 2>/dev/null) && [ -n "$tool" ] && break
    [ -z "$tool" ] || break
    sleep 0.1
  done
  kill -TERM "$pid"
  wait "$pid"
  code=$?
  out=$(cat "$work/interrupted.log")
}
FAKE_XCODES=slow interrupted xcodes
check "an interrupted run says so (got $code)" [ "$code" = 130 ]
check "a child of xcodes ends with it ($tool)" [ -n "$tool" ]
check "and is gone" no_process "$tool"
cleaned "interrupted in xcodes"
FAKE_XIP_SLOW=1 interrupted stock
check "an interrupt waits for xip" has "waiting for xip to end"
check "which ends by itself" grep -q ended "$FAKE_CALLS"
cleaned "interrupted in xip"

bench --quick --xcodes "$work/none"
check "without xcodes its arm is left out" [ "$code" = 0 ]
check "and that is said" has "its arm is left out"
bench --quick --arms "native unxip"
check "an unknown arm is refused" [ "$code" = 2 ]
echo "<html>" >"$work/downloads/page.xip"
xip="$work/downloads/page.xip" bench --quick
check "a file that is no archive is refused" has "isn't a .xip"
[ "$fails" = 0 ] || {
  echo "$out"
  exit 1
}
