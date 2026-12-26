#!/usr/bin/env bash
# One-off, not for merging: lavapipe builds against each other, and which generated shaders cost most.
#
#   scripts/bench/hot-shaders.sh --lib64 NAME=DIR ... [--profile] [--rounds N] [--no-quiet-gate] [--out DIR]
#
# Each arm is a copy of the renderer's lib64 with another libvulkan_lvp.so. One AVD per arm, its first boot not
# measured, then warm boots with the arm order rotated every round. With --profile there are no measurements: each
# boot scrolls Settings and swipes the launcher under perf, with the driver's log of generated functions
# (SIMEE_JITLOG, bench/hot-shaders in the Mesa fork).
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"
port=5760 settle=45 window=20 profile=0 names=() dirs=()
while [ $# -gt 0 ]; do
  case $1 in
    --lib64) names+=("${2%%=*}"); dirs+=("${2#*=}"); shift 2 ;;
    --profile) profile=1; shift ;;
    *) bench_opt "$@"; shift "$BENCH_SHIFT" ;;
  esac
done
arms="${names[*]}"
for d in "${dirs[@]}"; do [ -f "$d/vulkan/libvulkan_lvp.so" ] || bench_die "no lavapipe in $d"; done
android_env
image_dir system-images/android-36/default/x86_64
android_port "$port"
bench_start hot-shaders
emu_ready
simee_ready
serial=emulator-$port
evidence="$BENCH_OUT/evidence"
[ "$profile" = 0 ] || : "${PERF_BIN:?--profile needs perf}"
mkdir -p "$evidence"
lscpu >"$evidence/lscpu.txt"
bad=0
problem() { bad=$((bad + 1)); echo "round $BENCH_ROUND $ARM: $*" | tee -a "$evidence/problems.txt" >&2; }
sh_() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" 2>/dev/null | tr -d '\r'; }
# own PID: that process's own CPU seconds, without its children's.
own() { sed 's/^.*) //' "/proc/$1/stat" 2>/dev/null | awk -v t="$(getconf CLK_TCK)" '{ printf "%.2f", ($12 + $13) / t }'; }
tree() { cpu_s "$BOOT_PID"; }
mark() { M_A=$(tree); M_E=$(own "$BOOT_PID"); M_Q=$(own "$QEMU_PID"); M_T=$(now); }
# since_mark LABEL [FRAMES]: cores of emu and of QEMU since mark, and emu's CPU per frame.
since_mark() {
  local e q t a
  a=$(tree)
  e=$(own "$BOOT_PID"); q=$(own "$QEMU_PID"); t=$(now)
  bench_sample "$ARM" "$1: emu cores" "$(awk -v a="$M_E" -v b="$e" -v s="$M_T" -v t="$t" 'BEGIN { printf "%.3f", (b - a) / (t - s) }')"
  bench_sample "$ARM" "$1: QEMU cores" "$(awk -v a="$M_Q" -v b="$q" -v s="$M_T" -v t="$t" 'BEGIN { printf "%.3f", (b - a) / (t - s) }')"
  bench_sample "$ARM" "$1: all cores" "$(awk -v a="$M_A" -v b="$a" -v s="$M_T" -v t="$t" 'BEGIN { printf "%.3f", (b - a) / (t - s) }')"
  [ "${2:-0}" -gt 0 ] || return 0
  bench_sample "$ARM" "$1: emu CPU per frame, ms" "$(awk -v a="$M_E" -v b="$e" -v f="$2" 'BEGIN { printf "%.2f", (b - a) * 1000 / f }')"
  bench_sample "$ARM" "$1: frames per second" "$(awk -v s="$M_T" -v t="$t" -v f="$2" 'BEGIN { printf "%.2f", f / (t - s) }')"
}
# Host-side swipes (the display socket), so no `input` process starts in the guest.
swipes() {
  local i
  for i in $(seq 1 "$1"); do
    with_timeout "$BENCH_SIMEE" swipe "$avd" 360 1000 360 300 >/dev/null 2>&1 || problem "swipe failed"
    sleep 1
    with_timeout "$BENCH_SIMEE" swipe "$avd" 360 300 360 1000 >/dev/null 2>&1 || problem "swipe failed"
    sleep 1
  done
}
settings() {
  local app=com.android.settings stats frames p
  sh_ am force-stop $app
  sh_ am start -W -n $app/.Settings >"$evidence/$BENCH_ROUND-$ARM-start.txt"
  bench_sample "$ARM" "Settings: start, ms" "$(sed -n 's/^TotalTime: //p' "$evidence/$BENCH_ROUND-$ARM-start.txt" | grep . || echo failed)"
  sleep 10
  sh_ dumpsys gfxinfo $app reset >/dev/null
  mark
  swipes 10
  stats=$(sh_ dumpsys gfxinfo $app)
  printf '%s\n' "$stats" >"$evidence/$BENCH_ROUND-$ARM-gfxinfo.txt"
  frames=$(printf '%s\n' "$stats" | sed -n 's/^Total frames rendered: //p' | head -1)
  since_mark "Settings scroll" "${frames:-0}"
  bench_sample "$ARM" "Settings scroll: frames" "${frames:-failed}"
  [ "${frames:-0}" -gt 0 ] || problem "Settings scroll drew no frames"
  for p in 50 90 99; do
    bench_sample "$ARM" "Settings scroll: frame time p$p, ms" "$(printf '%s\n' "$stats" | sed -n "s/^${p}th percentile: \([0-9]*\)ms.*/\1/p" | awk 'NR == 1 { v = $0 } END { print (v == "" ? "failed" : v) }')"
  done
}
# record NAME COMMAND...: that scene under perf, as raw samples with one level of callers and more.
record() {
  local name=$1 t="$evidence/$BENCH_ROUND-$ARM-$1" d="$BENCH_WORK/perf.data" rec
  shift
  # shellcheck disable=SC2024 # the redirect is this user's file on purpose
  sudo "$PERF_BIN" record -F 1499 -g -k mono -p "$BOOT_PID" -o "$d" >"$t-record.txt" 2>&1 &
  rec=$!
  sleep 1
  "$@"
  sudo pkill -INT -P "$rec" 2>/dev/null || sudo kill -INT "$rec"
  wait "$rec" || true
  sudo "$PERF_BIN" script -i "$d" --ns -F comm,tid,time,period,ip,sym,dso 2>/dev/null | python3 -I "$BENCH_DIR/hot-shaders-pack.py" | gzip >"$t-samples.txt.gz"
  sudo rm -f "$d"
  [ "$(zcat "$t-samples.txt.gz" | wc -l)" -gt 1000 ] || problem "$name: few samples"
}
settings_scene() {
  sh_ am force-stop com.android.settings
  sh_ am start -W -n com.android.settings/.Settings >/dev/null
  sleep 6
  record settings swipes 10
}
launcher_scene() { record launcher bench_jank "$evidence/$BENCH_ROUND-$ARM-jank.log" "$serial" "$BOOT_PID"; }
# exits: where QEMU's CPU goes during Settings swipes: KVM's own counters, exits by reason and time, and a host profile.
kvm_counts() { sudo sh -c 'cd /sys/kernel/debug/kvm && grep -H . $(find . -maxdepth 1 -type f)' 2>/dev/null | sed 's/^\.\///' | sort; }
exits() {
  local t="$evidence/$BENCH_ROUND-$ARM" d="$BENCH_WORK/kvm.data"
  {
    echo "host clocksource $(cat /sys/devices/system/clocksource/clocksource0/current_clocksource)"
    grep -H . /sys/module/kvm*/parameters/* 2>/dev/null
    echo "guest clocksource $(sh_ cat /sys/devices/system/clocksource/clocksource0/current_clocksource)"
    echo "guest cmdline $(sh_ cat /proc/cmdline)"
    echo "guest cpu $(sh_ grep -m1 '^flags' /proc/cpuinfo)"
  } >"$t-kvm.txt"
  sh_ am start -W -n com.android.settings/.Settings >/dev/null
  sleep 5
  cat /proc/"$QEMU_PID"/task/*/stat >"$t-tasks-0.txt"
  kvm_counts >"$t-counts-0.txt"; now >>"$t-kvm.txt"
  swipes 5
  kvm_counts >"$t-counts-1.txt"; now >>"$t-kvm.txt"
  cat /proc/"$QEMU_PID"/task/*/stat >"$t-tasks-1.txt"
  sh_ cat /proc/interrupts >"$t-interrupts-0.txt"
  swipes 3 & local s=$!
  (cd "$BENCH_WORK" && sudo "$PERF_BIN" kvm stat record -p "$QEMU_PID" -o "$d" sleep 10) >"$t-exits.txt" 2>&1
  wait "$s"
  sh_ cat /proc/interrupts >"$t-interrupts-1.txt"
  for e in vmexit msr ioport mmio; do echo "== $e"; sudo "$PERF_BIN" kvm -i "$d" stat report --event=$e 2>&1 | head -40; done >>"$t-exits.txt"
  sudo rm -f "$d"
  swipes 3 & s=$!
  sudo "$PERF_BIN" record -F 999 -g -p "$QEMU_PID" -o "$d" sleep 10 >/dev/null 2>&1
  wait "$s"
  sudo "$PERF_BIN" report -i "$d" --no-children -g none --sort comm,dso,sym --stdio 2>/dev/null | head -90 >"$t-host.txt"
  sudo "$PERF_BIN" report -i "$d" --no-children -G --sort sym --stdio --percent-limit 2 2>/dev/null | head -250 >"$t-stacks.txt"
  sudo rm -f "$d"
  # A 2 kHz clock on QEMU's threads interrupts the guest; each such exit names the guest's instruction.
  with_timeout "$BENCH_ADB" -s "$serial" root >/dev/null 2>&1; sleep 4
  with_timeout "$BENCH_ADB" -s "$serial" wait-for-device
  sh_ "echo 0 >/proc/sys/kernel/kptr_restrict; cat /proc/kallsyms" | gzip >"$t-kallsyms.txt.gz"
  sh_ 'for p in /proc/[0-9]*; do n=$(tr "\\0" " " <$p/cmdline 2>/dev/null); [ -n "$n" ] || continue; echo "== ${p#/proc/} $n"; grep " r-xp " $p/maps; done' 2>/dev/null | gzip >"$t-maps.txt.gz"
  sh_ top -b -n 1 -d 5 -m 25 >"$t-top.txt"
  local scene
  for scene in idle settings; do
    s=
    [ "$scene" = idle ] || { swipes 5 & s=$!; }
    sudo "$PERF_BIN" record -F 1999 -e cpu-clock -p "$QEMU_PID" -o "$d.clock" sleep 12 >/dev/null 2>&1 & local c=$!
    sudo "$PERF_BIN" record -e kvm:kvm_exit -p "$QEMU_PID" -o "$d" sleep 11 >/dev/null 2>&1
    wait "$c"; [ -z "$s" ] || wait "$s"
    sudo "$PERF_BIN" script -i "$d" -F comm,time,event,trace 2>/dev/null | gzip >"$t-rip-$scene.txt.gz"
    sudo rm -f "$d" "$d.clock"
  done
}
# wrap_qemu: the installed QEMU behind a script that, for a `huge` arm, puts the guest's RAM in a file of /dev/shm mapped
# at a 2 MiB boundary. The file is unlinked once QEMU has it open.
wrap_qemu() {
  local q
  q=$(find "$ANDROID_HOME/simee/qemu" -name qemu-system-x86_64 \( -type f -o -type l \) | sort | tail -1)
  [ -n "$q" ] || bench_die "no QEMU to wrap"
  [ -e "$q.real" ] || mv "$q" "$q.real"
  cat >"$q" <<'EOF'
#!/bin/bash
real="$0.real"
args=()
for a in "$@"; do
  if [ -e /dev/shm/simee-bench-huge ] && [[ $a == memory-backend-memfd,id=mem,size=*,share=on ]]; then
    size=${a#*size=}; size=${size%%,*}
    a="memory-backend-file,id=mem,size=$size,share=on,align=2M,mem-path=/dev/shm/simee-bench-ram-$$"
  fi
  args+=("$a")
done
exec "$real" "${args[@]}"
EOF
  chmod +x "$q"
  "$q" --version | head -1 >>"$evidence/facts.txt"
}
# host_arm ARM: 2 MiB pages in /dev/shm for a `huge` arm, none otherwise.
host_arm() {
  rm -f /dev/shm/simee-bench-*
  case $1 in
    huge*) sudo mount -o remount,huge=always /dev/shm; : >/dev/shm/simee-bench-huge ;;
    *) sudo mount -o remount,huge=never /dev/shm ;;
  esac
  echo "$BENCH_ROUND $1 $(grep ' /dev/shm ' /proc/mounts)" >>"$evidence/facts.txt"
}
# arm_flags ARM: how that arm boots.
arm_flags() {
  local i
  want=libvulkan_lvp flags=(-accel off -gpu lavapipe)
  for i in "${!names[@]}"; do [ "${names[i]}" != "$1" ] || mode="emu:SIMEE_RENDERER=${dirs[i]}"; done
  [ "$profile" = 0 ] || mode="$mode,SIMEE_JITLOG=$jitlog"
}
measure() {
  ARM=$1
  local avd="$avd_base-$1" log="$evidence/$BENCH_ROUND-$1-emu.log" lib want t0 out
  jitlog="$BENCH_WORK/jit-$BENCH_ROUND-$1"
  arm_flags "$ARM"
  host_arm "$ARM"
  t0=$(now)
  if ! BOOT_TIMEOUT=$limit android_boot "$mode" "$avd" "$port" "$log" "${flags[@]}"; then
    problem "no boot"
    bench_sample "$ARM" "warm boot, s" failed
    android_stop "$BOOT_PID" "$port"
    return 0
  fi
  bench_sample "$ARM" "warm boot, s" "$BOOT_S"
  bench_sample "$ARM" "launcher focused, s" "$(launcher_s "$serial" "$t0" 300)"
  bench_sample "$ARM" "boot: all CPU, s" "$(tree)"
  QEMU_PID=$(pgrep -P "$BOOT_PID" -f qemu-system | head -1)
  [ -n "$QEMU_PID" ] || { problem "no QEMU child"; android_stop "$BOOT_PID" "$port"; return 0; }
  bench_sample "$ARM" "boot: emu CPU, s" "$(own "$BOOT_PID")"
  bench_sample "$ARM" "boot: QEMU CPU, s" "$(own "$QEMU_PID")"
  # What really ran: QEMU's binary, its accelerator, the renderer and the Vulkan driver.
  lib=$(awk '{ print $6 }' "/proc/$BOOT_PID/maps" | grep -E 'gfxstream_backend|libvulkan_|libvk_' | sort -u | tr '\n' ' ')
  {
    echo "$BENCH_ROUND $ARM qemu: $(readlink "/proc/$QEMU_PID/exe") $(tr '\0' ' ' <"/proc/$QEMU_PID/cmdline" | grep -oE 'tcg[^ ]*|accel[ =]kvm[^ ]*' | head -2 | tr '\n' ' ')"
    echo "$BENCH_ROUND $ARM renderer: $lib"
  } >>"$evidence/facts.txt"
  grep -q "$want" <<<"$lib" || problem "no $want loaded: $lib"
  grep -m1 'guest CPU on' "$log" >>"$evidence/facts.txt"
  sha256sum "$(awk '/libvulkan_lvp/ { print $6; exit }' "/proc/$BOOT_PID/maps")" >>"$evidence/facts.txt"
  sleep "$settle"
  with_timeout "$BENCH_SIMEE" screenshot "$avd" "$evidence/$BENCH_ROUND-$ARM-launcher.png" >/dev/null 2>&1 || problem "screenshot failed"
  if [ "$profile" = 1 ]; then
    settings_scene
    with_timeout "$BENCH_SIMEE" screenshot "$avd" "$evidence/$BENCH_ROUND-$ARM-settings.png" >/dev/null 2>&1
    launcher_scene
    cp "/proc/$BOOT_PID/maps" "$evidence/$BENCH_ROUND-$ARM-maps.txt"
    android_stop "$BOOT_PID" "$port"
    gzip -c "$jitlog".* >"$evidence/$BENCH_ROUND-$ARM-jitlog.txt.gz" || problem "no log of generated functions"
    return 0
  fi
  mark
  sleep "$window"
  since_mark idle
  settings
  with_timeout "$BENCH_SIMEE" screenshot "$avd" "$evidence/$BENCH_ROUND-$ARM-settings.png" >/dev/null 2>&1 || problem "screenshot failed"
  mark
  if out=$(BENCH_CALL_TIMEOUT=300 bench_jank "$evidence/$BENCH_ROUND-$ARM-jank.log" "$serial" "$BOOT_PID"); then
    since_mark "launcher swipes" "$(jank_field frames "$out")"
  else
    problem "android-jank.sh failed"
  fi
  bench_sample "$ARM" "launcher swipes: frames" "$(jank_field frames "$out")"
  bench_sample "$ARM" "launcher swipes: frame time p50, ms" "$(jank_field p50 "$out")"
  bench_sample "$ARM" "launcher swipes: frame time p90, ms" "$(jank_field p90 "$out")"
  bench_sample "$ARM" "memory: RSS of the process tree, MB" "$(rss_mb "$BOOT_PID")"
  { sudo grep -A 25 -E "simee-bench-ram|memfd:" "/proc/$QEMU_PID/smaps" | grep -E "^[0-9a-f]+-|^(Rss|ShmemPmdMapped):"; kvm_counts | grep -E 'pages_|^exits|tlb'; grep -E 'Shmem|MemAvail' /proc/meminfo; } >"$evidence/$BENCH_ROUND-$ARM-pages.txt"
  bench_sample "$ARM" "2 MiB pages mapped" "$(kvm_counts | sed -n 's/^pages_2m://p')"
  bench_sample "$ARM" "host shared memory, MB" "$(awk '/^Shmem:/ { print int($2 / 1024) }' /proc/meminfo)"
  with_timeout "$BENCH_ADB" -s "$serial" logcat -d -b crash >"$evidence/$BENCH_ROUND-$ARM-crash.txt" 2>/dev/null
  bench_sample "$ARM" "guest crashes logged" "$(grep -cE 'FATAL EXCEPTION|Fatal signal' "$evidence/$BENCH_ROUND-$ARM-crash.txt")"
  bench_sample "$ARM" "ANRs logged" "$(sh_ logcat -d -b events | grep -c am_anr)"
  kill -0 "$BOOT_PID" 2>/dev/null || problem "emu died"
  # Does the host's frame follow the screen (#4714)?
  "$BENCH_ADB" -s "$serial" emu screenshot "$evidence/$BENCH_ROUND-$ARM-host.png" >/dev/null 2>&1
  with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$evidence/$BENCH_ROUND-$ARM-guest.png" 2>/dev/null
  android_stop "$BOOT_PID" "$port"
}
wrap_qemu
avd_base="bench-hs-$$" limit=600 jitlog=/dev/null
{ ls -l /dev/kvm /dev/udmabuf; id; } 2>&1 | tee -a "$evidence/facts.txt"
read -r -a order <<<"$arms"
n=${#order[@]}
start=${ARM_OFFSET:-0}
for ARM in "${order[@]}"; do
  BENCH_ROUND=0
  avd_create "$avd_base-$ARM" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  arm_flags "$ARM"
  host_arm "$ARM"
  if BOOT_TIMEOUT=$((limit * 2)) android_boot "$mode" "$avd_base-$ARM" "$port" "$evidence/0-$ARM-emu.log" "${flags[@]}"; then
    bench_log "$ARM: first boot ${BOOT_S}s (not measured)"
    echo "0 $ARM first boot $BOOT_S" >>"$evidence/facts.txt"
    sleep 60
    kill -0 "$BOOT_PID" 2>/dev/null || problem "emu died after its first boot"
  else problem "the first boot failed"; fi
  android_stop "$BOOT_PID" "$port"
done
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for i in $(seq 0 $((n - 1))); do measure "${order[$(((i + BENCH_ROUND - 1 + start) % n))]}"; done
  cp "$BENCH_SAMPLES" "$evidence/samples.tsv"
done
bench_finish "${arms// /,}" "GitHub runner, not publishable; $(sed -n 's/^Model name: *//p' "$evidence/lscpu.txt")"
cat "$evidence/facts.txt"
[ "$bad" = 0 ] || { echo "$bad problem(s):"; cat "$evidence/problems.txt"; exit 1; }
