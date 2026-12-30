#!/bin/bash
# pg-walk.sh PLAYGROUND.app < pg-screens.txt: every screen outside a simulator, one fresh process each. A line is
# id|initial tab|row to open. Pictures and trees go to $O/w. An optional 4th field adds steps (probe.m) after opening.
cd "$(dirname "$0")" || exit 1
. ./env.sh
export CHILD_A11Y=1
mkdir -p "$O/w"
while IFS='|' read -r id tab row more; do
  s="wait 2${row:+;open $row}${more:+;$more}"
  CHILD_PLAYGROUND_INITIAL_TAB=$tab APP=$1 METAL=1 CHILD_SCRIPT="$s;tree $id;pic $id;mem;quit" LAUNCH_TIMEOUT=${T:-40} \
    LOGF=$O/w/$id.log LINES_MAX=2 bash run.sh >"$O/w/$id.crash" 2>&1
  mv "$O/$id-ca.png" "$O/$id-layer.png" "$O/$id.json" "$O/w/" 2>/dev/null
  echo "$id: $(grep -E "^(probe (open|tree $id|picture $id-ca|footprint)|launch: signal)" "$O/w/$id.log" | tr '\n' ';')"
done
