#!/usr/bin/env bash
# One-off trial for #3886: two gfxstream fork releases under the same emu, guest and host.
#
#   scripts/bench/fork-renderer-trial.sh --old LIB64 --new LIB64 [--settle S] [--rounds N] [--no-quiet-gate] [--out DIR]
#
# --mesa LIB64 adds two arms on --new's gfxstream: lvp (the SDK's lavapipe, not SwiftShader) and
# mesa (LIB64 is --new with its lavapipe manifest naming the distribution's Mesa).
#
# Each round boots a new AVD per arm (the order alternates), proves from /proc/<emu>/maps which
# library it loaded, then scrolls the Settings app with HWUI on GL, on Vulkan, and on Vulkan with
# every thread of the emu process (not QEMU) confined to CPU 0. CPU is the emu process's own:
# the renderer, SwiftShader and the devices, without QEMU and its vCPUs. gfxstream's own threads
# (RenderThread) are also counted alone, in ns: SwiftShader's workers are nearly all of the rest. It ends with starts and
# force-stops of a Vulkan app and a shutdown, and records crashes and exit statuses.
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"
. "$(dirname "$0")/app-trial.sh"
old="" new="" mesa="" mesa_old="" gpu_manifest="" settle=60 port=5700
while [ $# -gt 0 ]; do
  case $1 in
    --old) old=$2; shift 2 ;;
    --new) new=$2; shift 2 ;;
    --mesa) mesa=$2; shift 2 ;;
    # mesaold: --old's gfxstream on this LIB64's lavapipe (LIB64 is --old with the pinned lavapipe).
    --mesa-old) mesa_old=$2; shift 2 ;;
    # Three arms on --new: new (SwiftShader), gpu (this manifest's driver), gpudma (the same, dma-bufs).
    --gpu) gpu_manifest=$2; shift 2 ;;
    --settle) settle=$2; shift 2 ;;
    *) bench_opt "$@"; shift "$BENCH_SHIFT" ;;
  esac
done
for d in "$old" "$new"; do [ -f "$d/libgfxstream_backend.so" ] || bench_die "no libgfxstream_backend.so in '$d'"; done
android_env
image_dir system-images/android-36/default/x86_64
android_port "$port"
bench_start fork-renderer-trial
emu_ready
simee_ready
serial=emulator-$port
evidence="$BENCH_OUT/evidence"
mkdir -p "$evidence"
bad=0
problem() { bad=$((bad + 1)); echo "round $BENCH_ROUND $ARM: $*" | tee -a "$evidence/problems.txt" >&2; }
sh_() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" 2>/dev/null | tr -d '\r'; }
shot() { with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$evidence/$BENCH_ROUND-$ARM-$1.png" 2>/dev/null; }
# threads FILE: CPU ns of every live thread (schedstat), and of the whole process (ticks, ended threads included).
threads() {
  python3 -I - "$BOOT_PID" >"$1" <<'PY'
import json, os, sys
pid = sys.argv[1]
s = open(f'/proc/{pid}/stat').read()
f = s[s.rindex(')') + 2:].split()
out = {'process': (int(f[11]) + int(f[12])) / os.sysconf('SC_CLK_TCK'), 'threads': {}}
for t in os.listdir(f'/proc/{pid}/task'):
    try:
        d = f'/proc/{pid}/task/{t}/'
        out['threads'][t] = open(d + 'comm').read().strip(), int(open(d + 'schedstat').read().split()[0])
    except OSError:
        pass
json.dump(out, sys.stdout)
PY
}
# cpu_between A B: "process RenderThread" CPU seconds; the threads' breakdown goes to $3.
cpu_between() {
  python3 -I - "$1" "$2" "$3" <<'PY'
import collections, json, re, sys
a, b = (json.load(open(p)) for p in sys.argv[1:3])
by = collections.Counter()
for t, (comm, n) in b['threads'].items():
    old = a['threads'].get(t)
    by[re.sub(r'[-:]?\d+$', '', comm)] += n - (old[1] if old else 0)
total = b['process'] - a['process']
json.dump({c: n / 1e9 for c, n in by.most_common()}, open(sys.argv[3], 'w'))
print(f"{total:.2f} {by['RenderThread'] / 1e9:.5f}")
PY
}
app=com.android.settings
# scroll NAME HWUI: the Settings app, restarted on that HWUI pipeline, scrolled.
scroll() {
  local name=$1 hwui=$2 i stats pipe frames total rt p t="$evidence/$BENCH_ROUND-$ARM-$1"
  sh_ setprop debug.hwui.renderer "$hwui"
  sh_ am force-stop $app
  sh_ am start -W -n $app/.Settings >/dev/null
  sleep 4
  shot "$name"
  sh_ dumpsys gfxinfo $app reset >/dev/null
  threads "$BENCH_WORK/a.json"
  for i in 1 2 3 4 5 6 7 8 9 10; do
    sh_ input swipe 360 1000 360 300 250
    sleep 0.6
    sh_ input swipe 360 300 360 1000 250
    sleep 0.6
  done
  threads "$BENCH_WORK/b.json"
  stats=$(sh_ dumpsys gfxinfo $app)
  printf '%s\n' "$stats" >"$t.gfxinfo.txt"
  read -r total rt < <(cpu_between "$BENCH_WORK/a.json" "$BENCH_WORK/b.json" "$t.threads.json")
  pipe=$(printf '%s\n' "$stats" | sed -n 's/^ *Pipeline=//p' | head -1)
  frames=$(printf '%s\n' "$stats" | sed -n 's/^Total frames rendered: //p' | head -1)
  echo "$BENCH_ROUND $ARM $name pipeline: $pipe" >>"$evidence/facts.txt"
  case $hwui:$pipe in skiavk:*Vulkan* | skiagl:*OpenGL*) ;; *) problem "$name ran on pipeline '$pipe'" ;; esac
  bench_sample "$ARM" "$name: emu CPU, s" "${total:-failed}"
  bench_sample "$ARM" "$name: gfxstream threads' CPU, s" "${rt:-failed}"
  bench_sample "$ARM" "$name: frames" "${frames:-failed}"
  if [ "${frames:-0}" -gt 0 ]; then
    bench_sample "$ARM" "$name: emu CPU per frame, ms" "$(awk -v c="$total" -v f="$frames" 'BEGIN { printf "%.3f", c * 1000 / f }')"
    bench_sample "$ARM" "$name: gfxstream threads' CPU per frame, ms" "$(awk -v c="$rt" -v f="$frames" 'BEGIN { printf "%.3f", c * 1000 / f }')"
  else
    problem "$name: no frames"
  fi
  for p in 50 90 99; do
    bench_sample "$ARM" "$name: frame time p$p, ms" "$(printf '%s\n' "$stats" | sed -n "s/^${p}th percentile: \([0-9]*\)ms.*/\1/p" | head -1)"
  done
}
# profile NAME HWUI: in round 1 only and after that round's measured scroll, the same scroll under
# `perf record`, reported by library, by symbol and by thread. Needs PERF_BIN (host-gpu-trial.sh).
profile() {
  [ -n "${PERF_BIN:-}" ] && [ "$BENCH_ROUND" = 1 ] || return 0
  local t="$evidence/$BENCH_ROUND-$ARM-$1-perf" data="$BENCH_WORK/perf.data" i rec
  sh_ setprop debug.hwui.renderer "$2"
  sh_ am force-stop $app
  sh_ am start -W -n $app/.Settings >/dev/null
  sleep 4
  sudo "$PERF_BIN" record -F 999 -g -p "$BOOT_PID" -o "$data" >/dev/null 2>&1 &
  rec=$!
  sleep 1
  for i in 1 2 3 4 5 6 7 8 9 10; do
    sh_ input swipe 360 1000 360 300 250
    sleep 0.6
    sh_ input swipe 360 300 360 1000 250
    sleep 0.6
  done
  sudo kill -INT "$rec"
  wait "$rec" || true
  sudo "$PERF_BIN" report -i "$data" --no-children --sort dso --stdio 2>/dev/null | grep -v '^#' | sed '/^$/d' | head -30 >"$t-dso.txt"
  sudo "$PERF_BIN" report -i "$data" --no-children --sort dso,sym -g none --percent-limit 0.3 --stdio 2>/dev/null | grep -v '^#' | sed '/^$/d' | head -120 >"$t-sym.txt"
  sudo "$PERF_BIN" report -i "$data" --no-children --sort comm --stdio 2>/dev/null | grep -v '^#' | sed '/^$/d' | head -30 >"$t-comm.txt"
  # Inclusive time per function (callees counted), to split the driver's rect, triangle and clear paths.
  sudo "$PERF_BIN" report -i "$data" --children --sort sym -g none --percent-limit 0.5 --stdio 2>/dev/null | grep -v '^#' | sed '/^$/d' | head -80 >"$t-incl.txt"
  # Per thread and library, so the guest's vCPU threads, the rasterizer threads and gfxstream's apart.
  sudo "$PERF_BIN" report -i "$data" --no-children --sort comm,dso -g none --percent-limit 0.5 --stdio 2>/dev/null | grep -v '^#' | sed '/^$/d' | head -60 >"$t-comm-dso.txt"
  sudo rm -f "$data"
}
# FORCE_STOP_SWEEP="0.2 0.4 ...": for each delay, 10 times: start Settings, wait, force-stop it. Counts
# permissioncontroller's crashes per delay; odd and even rounds go through the delays in opposite order.
force_stop_sweep() {
  local d i order crashes other log="$evidence/$BENCH_ROUND-$ARM-sweep"
  order=$FORCE_STOP_SWEEP
  [ $((BENCH_ROUND % 2)) = 1 ] || order=$(tr ' ' '\n' <<<"$order" | sed '1!G;h;$!d' | tr '\n' ' ')
  sh_ setprop debug.hwui.renderer skiavk
  for d in $order; do
    sh_ logcat -b crash -c
    for i in 1 2 3 4 5 6 7 8 9 10; do
      sh_ am start -n $app/.Settings >/dev/null
      sleep "$d"
      sh_ am force-stop $app
    done
    sleep 3
    sh_ logcat -d -b crash >"$log-$d.txt"
    crashes=$(grep -c "cannot be moved to .STARTED. in component com.android.permissioncontroller" "$log-$d.txt")
    other=$(grep -cE 'FATAL EXCEPTION|Fatal signal' "$log-$d.txt")
    echo "$BENCH_ROUND $ARM delay $d: permissioncontroller crashes $crashes, all crashes $other" | tee -a "$evidence/sweep.txt"
  done
}
# hang_dump WHY: emu's and QEMU's threads, twice, with adb's view, before the boot is torn down.
hang_dump() {
  local t="$evidence/$BENCH_ROUND-$ARM-hang" pid i
  {
    date -u +%T
    echo "$1"
    "$BENCH_ADB" devices
    timeout 10 "$BENCH_ADB" -s "$serial" shell 'uptime; getprop sys.boot_completed; getprop init.svc.bootanim' </dev/null 2>&1
    uptime
    free -m
  } >"$t.txt"
  for i in 1 2; do
    for pid in "$BOOT_PID" $(pgrep -P "$BOOT_PID"); do
      {
        echo "== $(date -u +%T) pid $pid $(tr '\0' ' ' <"/proc/$pid/cmdline" | cut -c1-120)"
        ps -L -o tid,stat,pcpu,time,wchan:24,comm -p "$pid"
        sudo timeout 90 gdb -p "$pid" -batch -ex 'set pagination off' -ex 'thread apply all bt 24' 2>&1
      } >>"$t-$i.stacks.txt"
    done
    sleep 10
  done
  timeout 20 "$BENCH_ADB" -s "$serial" logcat -d -b all </dev/null 2>&1 | tail -4000 | gzip >"$t-logcat.txt.gz"
  gzip -f "$t"-*.stacks.txt
}
measure() {
  ARM=$1
  local lib64=$2 gpu=$3 avd="bench-fork-$$-$BENCH_ROUND-$1" log="$evidence/$BENCH_ROUND-$1-emu.log" loaded want got i rc=running crashes
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  if ! android_boot "emu:EMU_QEMU=$EMU_QEMU,SIMEE_RENDERER=$lib64${4:+,$4}" "$avd" "$port" "$log" -accel on -gpu "$gpu"; then
    problem "no boot"
    hang_dump "no boot"
    bench_sample "$ARM" "cold boot, s" failed
    android_stop "$BOOT_PID" "$port"
    avd_delete "$avd"
    return 0
  fi
  bench_sample "$ARM" "cold boot, s" "$BOOT_S"
  grep -q 'guest CPU on KVM' "$log" || problem "no 'guest CPU on KVM' line"
  loaded=$(awk '/libgfxstream_backend/ { print $6; exit }' "/proc/$BOOT_PID/maps")
  want=$(sha256sum <"$lib64/libgfxstream_backend.so")
  got=$(sha256sum <"${loaded:-/dev/null}")
  [ "$want" = "$got" ] || problem "loaded '$loaded', not $lib64's library"
  {
    echo "$BENCH_ROUND $ARM loaded: $loaded ${got%% *}"
    echo "$BENCH_ROUND $ARM vulkan: $(awk '{ print $6 }' "/proc/$BOOT_PID/maps" | grep -iE 'lvp|lavapipe|swiftshader|vulkan|nvidia|radeon|intel' | sort -u | tr '\n' ' ')"
    echo "$BENCH_ROUND $ARM guest: egl=$(sh_ getprop ro.hardware.egl) vulkan=$(sh_ getprop ro.hardware.vulkan) hwui=$(sh_ getprop debug.hwui.renderer)"
  } >>"$evidence/facts.txt"
  sleep "$settle"
  shot launcher
  with_timeout "$BENCH_SIMEE" screenshot "$avd" "$evidence/$BENCH_ROUND-$ARM-host.png" >/dev/null 2>&1 || problem "simee screenshot failed"
  bench_sample "$ARM" "memory: RSS of the process tree, MB" "$(rss_mb "$BOOT_PID")"
  if [ -n "${FORCE_STOP_SWEEP:-}${APP_MODE:-}" ]; then
    if [ -n "${APP_MODE:-}" ]; then "${APP_MODE}_mode"; else force_stop_sweep; fi
    kill -0 "$BOOT_PID" 2>/dev/null || problem "emu died in the sweep"
    [ "$(sh_ getprop sys.boot_completed)" = 1 ] || { problem "the guest stopped answering"; hang_dump "after the sweep"; }
    # The guest's libhwui, once, to read the instruction at Settings' SIGILL.
    [ -e "$evidence/libhwui.so.gz" ] || { "$BENCH_ADB" -s "$serial" exec-out cat /system/lib64/libhwui.so </dev/null | gzip >"$evidence/libhwui.so.gz"; }
    android_stop "$BOOT_PID" "$port"
    avd_delete "$avd"
    return 0
  fi
  scroll gl skiagl
  scroll vulkan skiavk
  profile gl skiagl
  profile vulkan skiavk
  # A Vulkan app killed while it starts, the shape of #3878's crash.
  for i in 1 2 3 4 5 6; do
    sh_ am start -n $app/.Settings >/dev/null
    sleep 0.6
    sh_ am force-stop $app
  done
  sleep 2
  kill -0 "$BOOT_PID" 2>/dev/null || problem "emu died in the force-stop loop"
  taskset -a -c -p 0 "$BOOT_PID" >/dev/null || problem "taskset failed"
  scroll vulkan-one-cpu skiavk
  [ "$(sh_ getprop sys.boot_completed)" = 1 ] || problem "the guest stopped answering"
  sh_ logcat -d -b crash >"$evidence/$BENCH_ROUND-$ARM-crash.txt"
  crashes=$(grep -cE 'FATAL EXCEPTION|Fatal signal' "$evidence/$BENCH_ROUND-$ARM-crash.txt")
  bench_sample "$ARM" "guest crashes logged" "$crashes"
  # Shutdown, and emu's exit status.
  "$BENCH_ADB" -s "$serial" emu kill >/dev/null 2>&1
  for i in $(seq 1 300); do kill -0 "$BOOT_PID" 2>/dev/null || break; sleep 0.1; done
  if kill -0 "$BOOT_PID" 2>/dev/null; then problem "still running 30 s after emu kill"; else wait "$BOOT_PID"; rc=$?; fi
  echo "$BENCH_ROUND $ARM exit status: $rc" >>"$evidence/facts.txt"
  [ "$rc" = 0 ] || problem "exit status $rc"
  android_stop "$BOOT_PID" "$port"
  avd_delete "$avd"
}
lscpu >"$evidence/lscpu.txt"
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  # old and new swap places every round; so do the drivers. The two pairs swap every two.
  fork=(old new) drivers=(${mesa:+lvp mesa})
  case $((BENCH_ROUND % 2)) in 0) fork=(new old) drivers=(${mesa:+mesa lvp}) ;; esac
  order=("${fork[@]}" ${drivers[@]+"${drivers[@]}"})
  case $((BENCH_ROUND % 4)) in 0 | 3) order=(${drivers[@]+"${drivers[@]}"} "${fork[@]}") ;; esac
  # ONLY="new mesa": just those two, swapping places every round.
  if [ -n "${ONLY:-}" ]; then
    read -r -a order <<<"$ONLY"
    [ $((BENCH_ROUND % 2)) = 1 ] || order=("${order[1]}" "${order[0]}")
  fi
  if [ -n "$gpu_manifest" ]; then
    # GPU_ARMS picks the arms. Each round starts one arm later, and every other set runs backwards.
    read -r -a arms <<<"${GPU_ARMS:-new gpu gpudma}"
    order=()
    for i in "${!arms[@]}"; do
      j=$(((i + BENCH_ROUND - 1) % ${#arms[@]}))
      if [ $(((BENCH_ROUND - 1) / ${#arms[@]} % 2)) = 0 ]; then order+=("${arms[j]}"); else order=("${arms[j]}" ${order[@]+"${order[@]}"}); fi
    done
  fi
  for arm in "${order[@]}"; do
    case $arm in
      # Google's prebuilt renderer, none of the fork's code.
      google) measure google "$GOOGLE_LIB64" swiftshader ;;
      old) measure old "$old" swiftshader ;;
      new) measure new "$new" swiftshader ;;
      lvp) measure lvp "$new" lavapipe ;;
      mesa) measure mesa "$mesa" lavapipe ;;
      mesaold) measure mesaold "$mesa_old" lavapipe ;;
      mesamid) measure mesamid "$MESA_MID" lavapipe ;;
      mesadma) measure mesadma "$mesa" lavapipe "EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf" ;;
      # lptN: the pinned lavapipe with N rasterizer threads (LP_NUM_THREADS; its default is one per CPU).
      lpt[0-9]*) measure "$arm" "$mesa" lavapipe "LP_NUM_THREADS=${arm#lpt}" ;;
      gpu) measure gpu "$new" host "EMU_TRIAL_VK_MANIFEST=$gpu_manifest" ;;
      # The SDK's own lavapipe, dma-bufs.
      sdkdma) measure sdkdma "$new" lavapipe "EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf" ;;
      gpudma) measure gpudma "$new" host "EMU_TRIAL_VK_MANIFEST=$gpu_manifest,EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf" ;;
    esac
  done
  cp "$BENCH_SAMPLES" "$evidence/samples.tsv"
done
bench_finish "old,new${mesa:+,lvp,mesa}" "GitHub runner, not publishable; $(sed -n 's/^Model name: *//p' "$evidence/lscpu.txt")"
cat "$evidence/facts.txt"
[ "$bad" = 0 ] || { echo "$bad problem(s):"; cat "$evidence/problems.txt"; exit 1; }
