#!/bin/bash
# The button tap, several ways, outside a simulator and (control) in a booted one you own: taps.sh [UDID]
cd "$(dirname "$0")" || exit 1
. ./env.sh
show() { grep -E 'tap |a11y|phase|button action|signal [^9]' "$1" | cut -c1-150; }
export LAUNCH_TIMEOUT=6 CHILD_TAP=201,453
for v in X=1 EVENT_TIME=1 "EVENT_TIME=1 HOLD=250" TOUCH_ENQUEUE=1 A11Y=1; do
  n=$(echo "$v" | tr -c 'A-Z0-9\n' _)
  echo "== host $v"
  (
    for e in $v; do export "CHILD_${e?}"; done
    LOGF=$O/t-$n.log bash run.sh >/dev/null 2>&1
  )
  show "$O/t-$n.log"
  cp "$O/app-after.png" "$O/after-host-$n.png"
  [ -n "$1" ] || continue
  echo "== sim $v"
  (
    for e in $v; do export "SIMCTL_CHILD_${e?}"; done
    SIMCTL_CHILD_DRIVE_ONLY=1 SIMCTL_CHILD_OUT=$O SIMCTL_CHILD_TAP=201,453 SIMCTL_CHILD_DYLD_INSERT_LIBRARIES=$O/fakes.dylib timeout 7 xcrun simctl launch --console --terminate-running-process "$1" dev.simee.hostapp >"$O/s-$n.log" 2>&1
  )
  show "$O/s-$n.log"
done
