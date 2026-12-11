#!/usr/bin/env bash
# The no-adb/no-simctl gate (#3346, the milestone's definition of done is #2489).
#
#   scripts/automobile-gate.sh run -- <cmd...>   run a command with the shims first on PATH
#   scripts/automobile-gate.sh report <log>      print the escaped calls; exit 1 if there are any
#
# The shims in scripts/automobile-gate/ append {tool, argv, cwd, parent} as one JSON line to
# $SIMEE_GATE_LOG (a fresh file under $TMPDIR unless set) and exit 127. `xcrun` fails only for
# simctl, devicectl and xctrace. simee's own adb client doesn't use the binary, so it is unaffected.
# AutoMobile's own daemon and CtrlProxy management are switched off through its environment so it
# can't start an adb server or install a CtrlProxy itself; override with SIMEE_GATE_ENV (space
# separated NAME=value pairs).
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)

usage() {
  echo "usage: scripts/automobile-gate.sh run -- <cmd...> | report <log>" >&2
  exit 2
}

run() {
  [ "${1:-}" = -- ] && shift
  [ $# -gt 0 ] || usage
  if [ -z "${SIMEE_GATE_LOG:-}" ]; then
    SIMEE_GATE_LOG=$(mktemp "${TMPDIR:-/tmp}/simee-gate.XXXXXX")
  fi
  export SIMEE_GATE_LOG
  local pair
  # shellcheck disable=SC2086 # the pairs are split on purpose
  for pair in ${SIMEE_GATE_ENV:-AUTOMOBILE_MANAGED_ADB_SERVER=0 AUTOMOBILE_CTRL_PROXY_MANAGED=0 AUTOMOBILE_DAEMON_MANAGED=0}; do
    # shellcheck disable=SC2163 # NAME=VALUE pairs: exporting the pair itself is the point
    export "$pair"
  done
  echo "gate: log $SIMEE_GATE_LOG" >&2
  PATH="$here/automobile-gate:$PATH" "$@"
}

report() {
  [ $# -eq 1 ] || usage
  [ -f "$1" ] || {
    echo "gate: no such log: $1" >&2
    exit 2
  }
  python3 -I - "$1" <<'PY'
import json, sys
from collections import defaultdict

groups = defaultdict(list)
for n, line in enumerate(open(sys.argv[1]), 1):
    if not line.strip():
        continue
    try:
        call = json.loads(line)
    except ValueError:
        print(f"gate: line {n} is not JSON: {line.strip()}", file=sys.stderr)
        sys.exit(2)
    argv = call.get("argv", [])
    # The subcommand is the first word that isn't an option (adb -s serial shell: "shell").
    skip, sub = False, ""
    for a in argv:
        if skip:
            skip = False
        elif a in ("-s", "-H", "-P", "-t", "-sdk", "--sdk", "-toolchain", "--toolchain"):
            skip = True
        elif not a.startswith("-"):
            sub = a
            break
    groups[(call.get("tool", "?"), sub)].append(call)
if not groups:
    print("gate: clean, no escaped calls")
    sys.exit(0)
total = sum(len(v) for v in groups.values())
print(f"gate: {total} escaped call(s)")
for (tool, sub), calls in sorted(groups.items()):
    print(f"\n{tool} {sub}: {len(calls)}")
    for c in calls:
        print(f"  {' '.join(c.get('argv', []))}\n    cwd: {c.get('cwd')}\n    parent: {c.get('parent', '').strip()}")
sys.exit(1)
PY
}

case ${1:-} in
  run)
    shift
    run "$@"
    ;;
  report)
    shift
    report "$@"
    ;;
  *) usage ;;
esac
