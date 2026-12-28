#!/bin/bash
# Runs an app (APP=path/to/X.app; default the test app) for LAUNCH_TIMEOUT seconds (METAL=1: with a GPU) with the service log and the fakes, and prints a crash's stack.
cd "$(dirname "$0")" || exit 1
. ./env.sh
ins=$O/services.dylib
[ -f "$O/fakes.dylib" ] && [ -z "$NOFAKES" ] && ins=$ins:$O/fakes.dylib
APP=${APP:-$O/HostApp.app}
N=$(basename "$APP" .app)
LOGF=${LOGF:-$O/app.log}
touch "$O/mark"
export LAUNCH_TIMEOUT=${LAUNCH_TIMEOUT:-15}
CHILD_OUT=$O CHILD_DYLD_INSERT_LIBRARIES=$ins "$O/launch" ${METAL:+--metal} "$R" "$H" "$APP/$N" "$@" >"$LOGF" 2>&1
cut -c1-260 "$LOGF" | head -n "${LINES_MAX:-90}"
if grep -Eq 'signal (4|5|6|9|10|11)$' "$LOGF"; then
  for _ in 1 2 3 4 5 6 7 8 9 10 11 12; do
    f=$(find ~/Library/Logs/DiagnosticReports -name "$N*" -newer "$O/mark" | head -1)
    [ -n "$f" ] && break
    sleep 1
  done
  [ -n "$f" ] && python3 -I crash.py "$f" "${FRAMES:-25}"
fi
