#!/usr/bin/env bash
# boot_matrix.sh <avd> <rounds> <arm>...: arm = name=emu options (use _ for spaces). Boots each arm per round, interleaved, the order
# reversed on odd rounds; each boot to sys.boot_completed and the launcher, then stops. Results: $RES/boot-<arm>-r<round>.boot.json
here=$(cd "$(dirname "$0")" && pwd); . "$here/env.sh"
avd=$1 rounds=$2; shift 2
arms=("$@")
for r in $(seq 1 $rounds); do
  order=("${arms[@]}"); [ $((r % 2)) = 0 ] && mapfile -t order < <(printf '%s\n' "${arms[@]}" | tac)
  for a in "${order[@]}"; do
    name=${a%%=*} opts=${a#*=}; opts=${opts//_/ }; [ "$opts" = "$a" ] && opts=
    "$here/boot_once.sh" "$avd" "boot-$name-r$r" $opts >/dev/null 2>&1
    "$here/stop.sh" "boot-$name-r$r"; sleep 5
    python3 -I -c "
import json;d=json.load(open('$RES/boot-$name-r$r.boot.json'));print('$name r$r', d['boot_completed_ms'], d['launcher_ms'], d['host_jiffies'])"
  done
done
