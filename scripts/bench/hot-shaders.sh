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
port=5760 settle=45 window=20 profile=0 guestprof=0 names=() dirs=() envs=()
while [ $# -gt 0 ]; do
  case $1 in
    --lib64) names+=("${2%%=*}"); dirs+=("${2#*=}"); shift 2 ;;
    --env) envs+=("$2"); shift 2 ;; # ARM=VAR=VALUE
    --profile) profile=1; shift ;;
    --guest-profile) profile=1; guestprof=1; shift ;;
    *) bench_opt "$@"; shift "$BENCH_SHIFT" ;;
  esac
done
arms="${names[*]}"
for d in "${dirs[@]}"; do [ -f "$d/vulkan/libvulkan_lvp.so" ] || bench_die "no lavapipe in $d"; done
android_env
image_dir "system-images/android-$IMAGE_API/$IMAGE_TAG/x86_64"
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
guest() {
  if [ -n "$QEMU_PID" ]; then own "$QEMU_PID"; return; fi
  cat "/proc/$BOOT_PID/task"/*/stat 2>/dev/null | awk -v t="$(getconf CLK_TCK)" '/\(vcpu/ { sub(/^.*\) /, ""); n += $12 + $13 } END { printf "%.2f", n / t }'
}
# emu's own CPU without the guest's.
host() { if [ -n "$QEMU_PID" ]; then own "$BOOT_PID"; else awk -v a="$(own "$BOOT_PID")" -v g="$(guest)" 'BEGIN { printf "%.2f", a - g }'; fi; }
mark() { M_A=$(tree); M_E=$(host); M_Q=$(guest); M_T=$(now); }
# since_mark LABEL [FRAMES]: cores of emu and of QEMU since mark, and emu's CPU per frame.
since_mark() {
  local e q t a
  a=$(tree)
  e=$(host); q=$(guest); t=$(now)
  bench_sample "$ARM" "$1: emu cores" "$(awk -v a="$M_E" -v b="$e" -v s="$M_T" -v t="$t" 'BEGIN { printf "%.3f", (b - a) / (t - s) }')"
  bench_sample "$ARM" "$1: guest cores" "$(awk -v a="$M_Q" -v b="$q" -v s="$M_T" -v t="$t" 'BEGIN { printf "%.3f", (b - a) / (t - s) }')"
  bench_sample "$ARM" "$1: all cores" "$(awk -v a="$M_A" -v b="$a" -v s="$M_T" -v t="$t" 'BEGIN { printf "%.3f", (b - a) / (t - s) }')"
  [ "${2:-0}" -gt 0 ] || return 0
  bench_sample "$ARM" "$1: emu CPU per frame, ms" "$(awk -v a="$M_E" -v b="$e" -v f="$2" 'BEGIN { printf "%.2f", (b - a) * 1000 / f }')"
  bench_sample "$ARM" "$1: frames per second" "$(awk -v s="$M_T" -v t="$t" -v f="$2" 'BEGIN { printf "%.2f", f / (t - s) }')"
}
# calm SCENE: waits until the guest used less than 0.25 cores over 15 s, for 10 minutes at most. Play Store images update
# their apps after a boot, on 2 to 3 cores for minutes, which is not what is measured (#5968).
calm() {
  local a b i
  for i in $(seq 0 40); do
    a=$(guest); sleep 15; b=$(guest)
    awk -v a="$a" -v b="$b" 'BEGIN { exit !((b - a) / 15 < 0.25) }' && break
  done
  echo "$BENCH_ROUND $ARM $1: calm after $i more waits" >>"$evidence/facts.txt"
  [ "$i" -lt 40 ] || problem "$1: never calm"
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
  calm "Settings scroll"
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
# guest_record BASE NAME COMMAND...: that scene three times: untouched, under simpleperf in the guest, and with KVM's exits traced.
guest_record() {
  local t=$1 name=$2 rec k=/data/local/tmp/sp.data
  shift 2
  mark
  "$@"
  since_mark "$name, untouched"
  "$BENCH_ADB" -s "$serial" root >/dev/null 2>&1
  sleep 3
  with_timeout "$BENCH_ADB" -s "$serial" wait-for-device
  sh_ 'id; echo 0 >/proc/sys/kernel/kptr_restrict; echo -1 >/proc/sys/kernel/perf_event_paranoid; which simpleperf; cat /proc/stat' >"$t-guest0.txt"
  "$BENCH_ADB" -s "$serial" shell "simpleperf record -a -e cpu-clock -f 997 -g --duration 120 -o $k" >"$t-simpleperf.txt" 2>&1 &
  rec=$!
  sleep 2
  mark
  "$@"
  since_mark "$name, under simpleperf"
  sh_ 'pkill -INT simpleperf'
  wait "$rec" || true
  sh_ 'cat /proc/stat; cat /proc/interrupts; ps -A -o PID,NAME' >"$t-guest1.txt"
  timeout 300 "$BENCH_ADB" -s "$serial" shell "simpleperf report -i $k --sort comm,dso,symbol -n --percent-limit 0.05" 2>&1 | gzip >"$t-report.txt.gz"
  timeout 600 "$BENCH_ADB" -s "$serial" shell "simpleperf report-sample -i $k --show-callchain | gzip" >"$t-samples.txt.gz" 2>"$t-samples-err.txt"
  "$BENCH_ADB" -s "$serial" shell rm -f "$k"
  [ "$(zcat "$t-samples.txt.gz" 2>/dev/null | grep -c '^sample:')" -gt 1000 ] || problem "$name: few guest samples"
  # shellcheck disable=SC2024 # the redirect is this user's file on purpose
  sudo "$PERF_BIN" record -e kvm:kvm_exit -a -m 4096 -o "$BENCH_WORK/kvm.data" >"$t-kvm-record.txt" 2>&1 &
  rec=$!
  sleep 1
  k=$(now)
  "$@"
  echo "seconds $(awk -v a="$k" -v b="$(now)" 'BEGIN { print b - a }')" >"$t-exits.txt"
  sudo pkill -INT -P "$rec" 2>/dev/null || sudo kill -INT "$rec"
  wait "$rec" || true
  sudo "$PERF_BIN" script -i "$BENCH_WORK/kvm.data" -F comm,trace 2>/dev/null | sed -E 's/rip 0x[0-9a-f]+//; s/^ +//' |
    awk '{ i = index($0, "info1"); print (i ? substr($0, 1, i + 24) : $0) }' | sort | uniq -c | sort -rn | head -300 >>"$t-exits.txt"
  sudo rm -f "$BENCH_WORK/kvm.data"
}
# record NAME COMMAND...: that scene under perf, as raw samples with one level of callers and more.
record() {
  local name=$1 t="$evidence/$BENCH_ROUND-$ARM-$1" d="$BENCH_WORK/perf.data" rec
  shift
  if [ "$guestprof" = 1 ]; then guest_record "$t" "$name" "$@"; return; fi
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
# arm_flags ARM: how that arm boots.
arm_flags() {
  local i
  want=libvulkan_lvp flags=(-accel on -gpu lavapipe)
  for i in "${!names[@]}"; do [ "${names[i]}" != "$1" ] || mode="emu:SIMEE_RENDERER=${dirs[i]}"; done
  for i in "${envs[@]}"; do [ "${i%%=*}" != "$1" ] || mode="$mode,${i#*=}"; done
  [ "$profile" = 0 ] || mode="$mode,SIMEE_JITLOG=$jitlog"
}
measure() {
  ARM=$1
  local avd="$avd_base-$1" log="$evidence/$BENCH_ROUND-$1-emu.log" lib want t0 out
  jitlog="$BENCH_WORK/jit-$BENCH_ROUND-$1"
  arm_flags "$ARM"
  t0=$(now)
  if ! BOOT_TIMEOUT=$limit android_boot "$mode" "$avd" "$port" "$log" "${flags[@]}"; then
    problem "no boot"
    bench_sample "$ARM" "warm boot, s" failed
    android_stop "$BOOT_PID" "$port"
    return 0
  fi
  bench_sample "$ARM" "warm boot, s" "$BOOT_S"
  bench_sample "$ARM" "vCPUs started, ms" "$(sed -n 's/^emu: vCPUs started \([0-9]*\) ms.*/\1/p' "$log" | head -1 | grep . || echo failed)"
  bench_sample "$ARM" "launcher focused, s" "$(launcher_s "$serial" "$t0" 300)"
  bench_sample "$ARM" "boot: all CPU, s" "$(tree)"
  QEMU_PID=$(pgrep -P "$BOOT_PID" -f qemu-system | head -1)
  bench_sample "$ARM" "boot: emu CPU, s" "$(host)"
  bench_sample "$ARM" "boot: guest CPU, s" "$(guest)"
  # What really ran: QEMU's binary, its accelerator, the renderer and the Vulkan driver.
  lib=$(awk '{ print $6 }' "/proc/$BOOT_PID/maps" | grep -E 'gfxstream_backend|libvulkan_|libvk_' | sort -u | tr '\n' ' ')
  {
    [ -z "$QEMU_PID" ] || echo "$BENCH_ROUND $ARM qemu: $(readlink "/proc/$QEMU_PID/exe") $(tr '\0' ' ' <"/proc/$QEMU_PID/cmdline" | grep -oE 'tcg[^ ]*|accel[ =]kvm[^ ]*' | head -2 | tr '\n' ' ')"
    echo "$BENCH_ROUND $ARM renderer: $lib"
  } >>"$evidence/facts.txt"
  grep -q "$want" <<<"$lib" || problem "no $want loaded: $lib"
  grep -E 'Gfxstream feature (Async|VulkanBatched)|sleeps while it waits|bench: . libraries|halted vCPUs' "$log" | sort -u >>"$evidence/facts.txt"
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
    gzip -c "$jitlog".* >"$evidence/$BENCH_ROUND-$ARM-jitlog.txt.gz" 2>/dev/null || true
    return 0
  fi
  calm idle
  mark
  sleep "$window"
  since_mark idle
  settings
  with_timeout "$BENCH_SIMEE" screenshot "$avd" "$evidence/$BENCH_ROUND-$ARM-settings.png" >/dev/null 2>&1 || problem "screenshot failed"
  calm "launcher swipes"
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
  with_timeout "$BENCH_ADB" -s "$serial" logcat -d -b crash >"$evidence/$BENCH_ROUND-$ARM-crash.txt" 2>/dev/null
  bench_sample "$ARM" "guest crashes logged" "$(grep -cE 'FATAL EXCEPTION|Fatal signal' "$evidence/$BENCH_ROUND-$ARM-crash.txt")"
  bench_sample "$ARM" "ANRs logged" "$(sh_ logcat -d -b events | grep -c am_anr)"
  kill -0 "$BOOT_PID" 2>/dev/null || problem "emu died"
  # Does the host's frame follow the screen (#4714)?
  "$BENCH_ADB" -s "$serial" emu screenshot "$evidence/$BENCH_ROUND-$ARM-host.png" >/dev/null 2>&1
  with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$evidence/$BENCH_ROUND-$ARM-guest.png" 2>/dev/null
  android_stop "$BOOT_PID" "$port"
}
avd_base="bench-hs-$$" limit=300 jitlog=/dev/null
{ ls -l /dev/kvm /dev/udmabuf; id; } 2>&1 | tee -a "$evidence/facts.txt"
read -r -a order <<<"$arms"
n=${#order[@]}
start=${ARM_OFFSET:-0}
# The host's adb key is there before the first device: one made at the same time as emu's can replace it (#5662).
"$BENCH_ADB" start-server
for _ in $(seq 1 20); do [ -s "$HOME/.android/adbkey.pub" ] && break; sleep 1; done
ls -l "$HOME/.android/adbkey.pub"
for ARM in "${order[@]}"; do
  BENCH_ROUND=0
  avd_create "$avd_base-$ARM" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  arm_flags "$ARM"
  if BOOT_TIMEOUT=$((limit * 2)) android_boot "$mode" "$avd_base-$ARM" "$port" "$evidence/0-$ARM-emu.log" "${flags[@]}"; then
    bench_log "$ARM: first boot ${BOOT_S}s (not measured)"
    echo "0 $ARM first boot $BOOT_S" >>"$evidence/facts.txt"
    # A trial of nothing: stop before the long part.
    if [ "$ARM" = sleep ]; then grep -q 'bench: 2 libraries changed' "$evidence/0-$ARM-emu.log" || bench_die "the sleep arm does not change both libraries"
    else grep -q 'sleeps while it waits' "$evidence/0-$ARM-emu.log" && bench_die "the $ARM arm is changed"; fi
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
