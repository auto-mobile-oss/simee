#!/bin/bash
# pg-simwalk.sh UDID PLAYGROUND.app < pg-screens.txt: the same walk in a booted simulator you made. Only the driver acts there
# (DRIVE_ONLY); the pictures are the simulator's own screenshots. Results go to $O/ws.
cd "$(dirname "$0")" || exit 1
. ./env.sh
U=$1
mkdir -p "$O/ws"
xcrun simctl install "$U" "$2"
while IFS='|' read -r id tab row more; do
  s="wait 3${row:+;open $row}${more:+;$more}"
  : >"$O/ws/$id.log"
  SIMCTL_CHILD_DYLD_INSERT_LIBRARIES=$O/fakes.dylib SIMCTL_CHILD_DRIVE_ONLY=1 SIMCTL_CHILD_A11Y=1 SIMCTL_CHILD_OUT=$O/ws \
    SIMCTL_CHILD_PLAYGROUND_INITIAL_TAB=$tab SIMCTL_CHILD_SCRIPT="$s;tree $id;pic $id;quit" \
    timeout 60 xcrun simctl launch --console --terminate-running-process "$U" dev.jasonpearson.automobile.Playground >"$O/ws/$id.log" 2>&1 </dev/null &
  for _ in $(seq 1 150); do
    grep -q SNAP "$O/ws/$id.log" && break
    sleep 0.3
  done
  xcrun simctl io "$U" screenshot "$O/ws/$id.png" >/dev/null 2>&1 </dev/null
  wait $!
  echo "$id: $(grep -E '^probe (open|tree)' "$O/ws/$id.log" | tr '\n' ';')"
done
