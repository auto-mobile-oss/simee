#!/usr/bin/env bash
# threads.sh <pid> <seconds>: per-thread CPU (cores) of a process over a window, by thread name, top 20.
pid=$1 secs=${2:-10}
snap() { for t in /proc/$pid/task/*; do echo "$(cat $t/comm | tr ' ' '_') $(awk '{print $14+$15}' $t/stat)"; done; }
a=$(snap); sleep $secs; b=$(snap)
paste <(echo "$a") <(echo "$b") | awk -v s=$secs '{d=$4-$2; n[$1]+=d} END{for(k in n) printf "%.2f %s\n", n[k]/100/s, k}' | sort -rn | head -20
