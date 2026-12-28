#!/usr/bin/env bash
# The no-adb/no-simctl gate (#3346, the milestone's definition of done is #2489).
#
#   scripts/automobile-gate.sh run [--record] [--simee] -- <cmd...>   run a command with the shims in its way
#   scripts/automobile-gate.sh sdk <real sdk or ''> <dir>   build the SDK overlay the shims need
#   scripts/automobile-gate.sh report <log>                 print the escaped calls; exit 1 if there are any
#   scripts/automobile-gate.sh by-tool <log>                the same calls as TSV: step, call family, count, background
#
# The shims in scripts/automobile-gate/ append {tool, argv, cwd, parent, step} as one JSON line to
# $SIMEE_GATE_LOG (a fresh file under $TMPDIR unless set) and exit 127: `adb` always, `xcrun` for
# simctl, devicectl and xctrace, `xcodebuild` for its test actions (how AutoMobile starts its iOS
# runner). --record runs the real tool after recording the call: it shows what a working AutoMobile
# asks for, and is never a pass, since every one of those calls escaped.
#
# AutoMobile runs $ANDROID_HOME/platform-tools/adb before it looks at PATH, so the shims are first
# on PATH and ANDROID_HOME and ANDROID_SDK_ROOT name an overlay of the real SDK whose adb is the
# shim. The gate is for AutoMobile: a call simee's own stock path makes runs the real tool and isn't
# recorded (the shims look at which program called them). --simee is for the opposite question, whether
# simee's own native paths need those tools (scripts/automobile-direct.py, #4749): simee's calls are
# recorded and refused like any other. simee runs /usr/bin/xcrun by its path, so there SIMEE_XCRUN
# names the shim. A `simee serve` or emulator started outside the gate is not under it.
#
# AutoMobile has no setting that stops it managing CtrlProxy, and its CLI always goes through its
# daemon (only its MCP server has a mode without one, --direct). What it does have is set here: it
# won't manage an adb server and, unless recording, won't download a CtrlProxy or use a local one
# (override with SIMEE_GATE_ENV, space separated NAME=value pairs). The rest shows up as escaped calls: the CtrlProxy install and runner through the shims, the daemon through gate_daemon_started
# (scripts/automobile-tool-run.sh).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

usage() {
  echo "usage: scripts/automobile-gate.sh run [--record] [--simee] -- <cmd...> | sdk <real sdk> <dir> | report <log> | by-tool <log>" >&2
  exit 2
}

# An SDK directory that links to the real one, except that platform-tools/adb runs the shim.
sdk_overlay() {
  [ $# -eq 2 ] || usage
  local real=$1 dir=$2 entry
  mkdir -p "$dir/platform-tools"
  if [ -n "$real" ]; then
    for entry in "$real"/*; do
      [ -e "$entry" ] && [ "${entry##*/}" != platform-tools ] || continue
      ln -sfn "$entry" "$dir/${entry##*/}"
    done
    for entry in "$real"/platform-tools/*; do
      [ -e "$entry" ] && [ "${entry##*/}" != adb ] || continue
      ln -sfn "$entry" "$dir/platform-tools/${entry##*/}"
    done
  fi
  # A script, not a link: the shim finds its library beside itself.
  printf '#!/usr/bin/env bash\nexec %q "$@"\n' "$here/automobile-gate/adb" >"$dir/platform-tools/adb"
  chmod +x "$dir/platform-tools/adb"
}

run() {
  export SIMEE_GATE_MODE=deny
  unset SIMEE_GATE_SIMEE
  while :; do
    case ${1:-} in
      --record) SIMEE_GATE_MODE=record ;;
      --simee)
        export SIMEE_GATE_SIMEE=1 SIMEE_XCRUN="$here/automobile-gate/xcrun"
        ;;
      *) break ;;
    esac
    shift
  done
  [ "${1:-}" = -- ] && shift
  [ $# -gt 0 ] || usage
  if [ -z "${SIMEE_GATE_LOG:-}" ]; then
    SIMEE_GATE_LOG=$(mktemp "${TMPDIR:-/tmp}/simee-gate.XXXXXX")
  fi
  export SIMEE_GATE_LOG
  gate_tmp=$(mktemp -d "${TMPDIR:-/tmp}/simee-gate-sdk.XXXXXX")
  trap 'rm -rf "${gate_tmp:?}"' EXIT
  export SIMEE_GATE_STEP_FILE="$gate_tmp/step"
  : >"$SIMEE_GATE_STEP_FILE"
  # The real SDK and adb, for record mode and for a harness that builds its own overlay.
  SIMEE_GATE_REAL_SDK=${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}
  if [ -z "$SIMEE_GATE_REAL_SDK" ] && [ -d "$HOME/Library/Android/sdk" ]; then
    SIMEE_GATE_REAL_SDK=$HOME/Library/Android/sdk
  fi
  SIMEE_GATE_REAL_ADB=${ADB:-$SIMEE_GATE_REAL_SDK/platform-tools/adb}
  [ -x "$SIMEE_GATE_REAL_ADB" ] || SIMEE_GATE_REAL_ADB=$(command -v adb || true)
  export SIMEE_GATE_REAL_SDK SIMEE_GATE_REAL_ADB
  sdk_overlay "$SIMEE_GATE_REAL_SDK" "$gate_tmp/sdk"
  export ANDROID_HOME="$gate_tmp/sdk" ANDROID_SDK_ROOT="$gate_tmp/sdk"
  local pair env="AUTOMOBILE_MANAGED_ADB_SERVER=0"
  [ "$SIMEE_GATE_MODE" = record ] || env+=" AUTOMOBILE_SKIP_CTRL_PROXY_DOWNLOAD=1"
  # shellcheck disable=SC2086 # the pairs are split on purpose
  for pair in ${SIMEE_GATE_ENV:-$env}; do
    export "${pair?}"
  done
  echo "gate: $SIMEE_GATE_MODE mode, log $SIMEE_GATE_LOG" >&2
  PATH="$here/automobile-gate:$PATH" "$@"
}

# The log grouped: `report` for a person (exit 1 when anything escaped), `by-tool` as TSV.
read_log() {
  [ $# -eq 2 ] || usage
  [ -f "$2" ] || {
    echo "gate: no such log: $2" >&2
    exit 2
  }
  python3 -I "$here/automobile-gate/report.py" "$1" "$2"
}

case ${1:-} in
  run)
    shift
    run "$@"
    ;;
  sdk)
    shift
    sdk_overlay "$@"
    ;;
  report | by-tool) read_log "$@" ;;
  *) usage ;;
esac
