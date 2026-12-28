#!/bin/bash
# Step 4: the same app binary outside a simulator and in a slim one that is already booted, by turns.
#   measure.sh UDID ROUNDS     UDID: a booted device you own, with HostApp.app installed.
# Time: the app's own "ms after process start" at its first committed frame, and the caller's wall time
# until that line. Memory: `footprint` (dirty, shared pages once) 5 s after launch.
cd "$(dirname "$0")" || exit 1
. ./env.sh
U=$1
n=${2:-3}
now() { python3 -c 'import time; print(int(time.time()*1000))'; }
wait_line() {
  for _ in $(seq 1 600); do
    grep -q 'first frame' "$1" 2>/dev/null && return 0
    sleep 0.05
  done
  return 1
}
fp() { # one process prints "Footprint:", several a summary with shared pages once
  footprint --noCategories "$@" 2>/dev/null | awk '/Footprint:/ { for (i = 1; i < NF; i++) if ($i == "Footprint:") { v = $(i+1); u = $(i+2) } }
    END { if (u == "GB") v *= 1024; if (u == "KB") v /= 1024; printf "%d", v }'
}
tree() { ps axo pid,ppid | awk -v r="$1" '{p[$1]=$2} END{for(i in p){j=i; while(j>1){if(j==r){print i; break} j=p[j]}}}'; }
uptime
for i in $(seq 1 "$n"); do
  l=$O/m-host-$i.log
  rm -f "$l"
  a=$(now)
  CHILD_DYLD_INSERT_LIBRARIES=$O/fakes.dylib LAUNCH_TIMEOUT=30 "$O/launch" "$R" "$H" "$O/HostApp.app/HostApp" >"$l" 2>&1 &
  wait_line "$l"
  b=$(now)
  p=$(sed -n 's/^launch: pid //p' "$l")
  sleep 5
  echo "round $i host: wall $((b - a)) ms, $(grep -o 'first frame.*' "$l"), footprint $(fp "$p") MB, processes $(tree "$p" | wc -l | tr -d ' ')"
  kill -9 "$p"
  wait
  l=$O/m-sim-$i.log
  rm -f "$l"
  a=$(now)
  xcrun simctl launch --console "$U" dev.simee.hostapp >"$l" 2>&1 &
  wait_line "$l"
  b=$(now)
  sleep 5
  s=$(pgrep -f "launchd_sim.*$U")
  all=()
  while read -r x; do all+=("$x"); done < <(tree "$s")
  p=$(pgrep -f "$U.*HostApp.app/HostApp" | head -1)
  echo "round $i slim: wall $((b - a)) ms, $(grep -o 'first frame.*' "$l"), app footprint $(fp "$p") MB, whole device $(fp "${all[@]}") MB, processes ${#all[@]}"
  xcrun simctl terminate "$U" dev.simee.hostapp
  wait
done
uptime
