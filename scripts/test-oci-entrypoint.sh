#!/usr/bin/env bash
# Tests packaging/oci/entrypoint.sh (#4245) with stub simee, emu, pkill and pgrep: what it installs, what it
# runs, and that a SIGTERM reaches the server and then the devices. The image itself is
# scripts/ci/oci-image.sh's to test, on a KVM runner.
# shellcheck disable=SC2016 # the stubs' bodies expand when they run
set -uo pipefail
entry=$(cd "$(dirname "$0")/.." && pwd)/packaging/oci/entrypoint.sh
work=$(mktemp -d "${TMPDIR:-/tmp}/test-oci-entrypoint.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, wanted, got
  if [ "$2" = "$3" ]; then
    echo "ok   $1"
  else
    printf 'FAIL %s\n  want: %s\n  got:  %s\n' "$1" "$2" "$3"
    fails=$((fails + 1))
  fi
}

export CALLS=$work/calls
mkdir "$work/bin"
stub() { # name, body
  printf '#!/usr/bin/env bash\n%s\n' "$2" >"$work/bin/$1"
  chmod +x "$work/bin/$1"
}
# The stubs must win: the real pkill would stop this host's emulators.
stub pkill 'echo "pkill $*" >>"$CALLS"'
stub pgrep 'exit 1'
stub emu 'echo "emu $*" >>"$CALLS"; echo "emu says"; case $1 in -accel-check) exit "${ACCEL_EXIT:-0}" ;; *) exit "${EMU_EXIT:-0}" ;; esac'
stub simee 'echo "simee $*" >>"$CALLS"
case $1 in
  mcp) cat ;;
  serve) trap "echo simee-term >>\"$CALLS\"; exit 143" TERM; echo up >"$CALLS.up"; while :; do sleep 0.05; done ;;
esac'
export PATH=$work/bin:$PATH
[ "$(command -v pkill)" = "$work/bin/pkill" ] || { echo "FAIL the pkill stub isn't first on PATH" && exit 1; }
unset SIMEE_PROVISION_API SIMEE_PROVISION_TAG
calls() {
  tr '\n' ';' <"$CALLS"
  : >"$CALLS"
}
: >"$CALLS"

out=$(echo message | bash "$entry" mcp --http 2>/dev/null)
check "mcp reads stdin, and stdout is the server's alone" message "$out"
check "it installs, runs the server with its arguments, then stops devices" \
  "emu -accel-check;emu -provision 36 -tag google_apis -abi x86_64;simee mcp --http;pkill -TERM -x emu;" "$(calls)"

SIMEE_PROVISION_API=35 SIMEE_PROVISION_TAG=default bash "$entry" mcp </dev/null >/dev/null 2>&1
check "the image to install is a setting" "emu -accel-check;emu -provision 35 -tag default -abi x86_64;simee mcp;pkill -TERM -x emu;" "$(calls)"

SIMEE_PROVISION_API=none bash "$entry" mcp </dev/null >/dev/null 2>&1
check "none installs nothing" "emu -accel-check;simee mcp;pkill -TERM -x emu;" "$(calls)"

rc=0
EMU_EXIT=3 bash "$entry" serve >/dev/null 2>&1 || rc=$?
check "a failed install is the exit status" 3 "$rc"
check "and starts no server" "emu -accel-check;emu -provision 36 -tag google_apis -abi x86_64;" "$(calls)"

rc=0
out=$(ACCEL_EXIT=1 bash "$entry" serve 2>&1) || rc=$?
check "with nothing to run a guest it fails" 1 "$rc"
check "with emu's reasons first" "emu says" "$(grep -v '/dev/kvm is missing' <<<"$out" | head -n 1)"
check "and downloads nothing" "emu -accel-check;" "$(calls)"

rc=0
out=$(bash "$entry" sh -c 'echo ran; exit 5' 2>&1) || rc=$?
check "another command runs as given" "ran 5" "$out $rc"
check "with no install" "" "$(calls)"

SIMEE_PROVISION_API=none bash "$entry" serve >/dev/null 2>&1 &
pid=$!
for _ in $(seq 1 200); do
  [ ! -e "$CALLS.up" ] || break
  sleep 0.05
done
kill -TERM "$pid"
rc=0
wait "$pid" || rc=$?
check "SIGTERM ends it with the server's status" 143 "$rc"
check "the server stops before the devices" "emu -accel-check;simee serve;simee-term;pkill -TERM -x emu;" "$(calls)"

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
