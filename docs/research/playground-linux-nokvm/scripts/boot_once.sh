#!/usr/bin/env bash
# boot_once.sh <avd> <label> [emu option]...
# Starts `emu -avd <avd>` on simee's own CPU (-accel off), times it to sys.boot_completed and to the launcher having
# the focus. Leaves emu running (pid in $RES/<label>.pid) and writes $RES/<label>.boot.json.
# EMU_TIMEOUT_MULTIPLIER is not set.
set -uo pipefail
. "$(dirname "$0")/env.sh"
avd=$1 label=$2; shift 2
mkdir -p "$RES"
unset EMU_X86_BOARD EMU_X86_CPU EMU_QEMU EMU_X86_CHECK EMU_X86_COUNT
"$ADB" start-server >/dev/null 2>&1
read -r u0 i0 s0 t0 < <(cpu_snap)
start=$(now_ms)
"$EMU" -avd "$avd" -port "$PORT" -no-audio -verbose -accel off "$@" >"$RES/$label.emu.log" 2>&1 &
pid=$!
echo $pid >"$RES/$label.pid"
boot_ms= launcher_ms=
while :; do
  kill -0 $pid 2>/dev/null || { echo "emu died"; break; }
  [ $(( $(now_ms) - start )) -lt 1500000 ] || { echo timeout; break; }
  if [ -z "$boot_ms" ]; then
    [ "$("$ADB" -s $SERIAL shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && boot_ms=$(( $(now_ms) - start ))
  elif grep -qE "mCurrentFocus=.*[Ll]auncher" < <(timeout 30 "$ADB" -s $SERIAL shell dumpsys window 2>/dev/null); then
    launcher_ms=$(( $(now_ms) - start )); break
  fi
  sleep 1
done
read -r u1 i1 s1 t1 < <(cpu_snap)
rss=$(awk '/VmRSS|VmHWM/{printf "%s=%s ",$1,$2}' /proc/$pid/status 2>/dev/null)
python3 -I - "$RES/$label.boot.json" "$label" "$avd" "${boot_ms:-null}" "${launcher_ms:-null}" "$((u1-u0))" "$((i1-i0))" "$((s1-s0))" "$((t1-t0))" "$rss" "$*" <<'PY'
import json,sys
f,label,avd,b,l,u,i,s,t,rss,opts=sys.argv[1:]
n=lambda x: None if x=="null" else int(x)
json.dump({"label":label,"avd":avd,"opts":opts,"boot_completed_ms":n(b),"launcher_ms":n(l),
 "host_jiffies":{"busy":int(u),"idle":int(i),"steal":int(s),"total":int(t)},"emu_rss":rss},open(f,"w"),indent=1)
PY
cat "$RES/$label.boot.json"
grep -m2 -E "guest CPU is simee" "$RES/$label.emu.log"
