#!/usr/bin/env bash
# What one run of the lab measures: every load with 1, 2 and 4 vCPUs, then two vCPUs on two cores against two threads of one.
set -euo pipefail
dir=$1
lab() { python3 -I "$(dirname "$0")/lab.py" run "$@" "$dir/kernel" "$dir"; }

# `loads` names the only ones that this run is about.
if [ -s "$(dirname "$0")/loads" ]; then
  lab --title "Some loads" --rounds 3 --only "$(cat "$(dirname "$0")/loads")"
  exit
fi
lab --title "All loads" --rounds 3
# The host's CPUs that share a core with CPU 0, and one that doesn't.
siblings=$(cat /sys/devices/system/cpu/cpu0/topology/thread_siblings_list)
echo "CPU 0's core: $siblings"
same=$(python3 -c "import re,sys; n=[int(x) for x in re.split('[,-]', sys.argv[1])]; print(f'{n[0]},{n[-1]}')" "$siblings")
other=$(for c in $(seq 0 $(($(nproc) - 1))); do case ",$same," in *",$c,"*) ;; *) echo "$c" && break ;; esac; done)
if [ "$same" != 0,0 ] && [ -n "$other" ]; then
  loads=compute,bigcode,read-shared,write-own,syscall,faults,first-code
  lab --title "Two on one core" --rounds 3 --cpus 2 --workers 1,2 --only $loads --taskset "$same"
  lab --title "Two on two cores" --rounds 3 --cpus 2 --workers 1,2 --only $loads --taskset "0,$other"
fi
