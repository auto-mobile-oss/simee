#!/usr/bin/env bash
# One-off for #4701, not for merging: Android with no KVM at all (/dev/kvm removed, QEMU's TCG), by renderer.
#
#   scripts/bench/software-renderer-trial.sh [--arms "A B"] [--rounds N] [--no-quiet-gate] [--out DIR]
#
# Arms: google (Google's prebuilt renderer on SwiftShader, simee's default before #4160), forkswift (simee's
# renderer on SwiftShader), lavapipe (nothing set: simee's default now, its renderer and patched lavapipe) and
# stock (the SDK emulator, forced to TCG). One AVD, warm boots, the arm order rotated every round. CPU is
# counted for emu (renderer and devices), for QEMU (the guest) and for the whole process tree.
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"
arms="google forkswift lavapipe" port=5760 settle=60 window=60
while [ $# -gt 0 ]; do
  case $1 in
    --arms) arms=$2; shift 2 ;;
    *) bench_opt "$@"; shift "$BENCH_SHIFT" ;;
  esac
done
[ -z "${EMU_QEMU:-}" ] || bench_die "EMU_QEMU is set: the pinned QEMU would not run"
android_env
image_dir system-images/android-36/default/x86_64
android_port "$port"
bench_start software-renderer-trial
emu_ready
simee_ready
serial=emulator-$port
evidence="$BENCH_OUT/evidence"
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
    bench_sample "$ARM" "Settings scroll: frame time p$p, ms" "$(printf '%s\n' "$stats" | sed -n "s/^${p}th percentile: \([0-9]*\)ms.*/\1/p" | grep -m1 . || echo failed)"
  done
}
profile() {
  [ -n "${PERF_BIN:-}" ] || return 0
  local d="$BENCH_WORK/perf.data" t="$evidence/$BENCH_ROUND-$ARM-perf" rec
  sudo "$PERF_BIN" record -F 499 -g -p "$BOOT_PID,$QEMU_PID" -o "$d" >/dev/null 2>&1 &
  rec=$!
  sleep 1
  swipes 6
  sudo pkill -INT -P "$rec" 2>/dev/null || sudo kill -INT "$rec"
  wait "$rec" || true
  sudo "$PERF_BIN" report -i "$d" --no-children --sort pid,dso -g none --percent-limit 0.3 --stdio 2>/dev/null | grep -v '^#' | sed '/^$/d' | head -40 >"$t-dso.txt"
  sudo "$PERF_BIN" report -i "$d" --no-children --sort dso,sym -g none --percent-limit 0.1 --stdio 2>/dev/null | grep -v '^#' | sed '/^$/d' | head -200 >"$t-sym.txt"
  sudo "$PERF_BIN" report -i "$d" --no-children --sort comm,dso -g none --percent-limit 0.3 --stdio 2>/dev/null | grep -v '^#' | sed '/^$/d' | head -60 >"$t-comm.txt"
  sudo rm -f "$d"
  [ -s "$t-sym.txt" ] || problem "empty profile"
}
measure() {
  ARM=$1
  local mode=emu log="$evidence/$BENCH_ROUND-$1-emu.log" lib want=swiftshader t0 out limit=900 flags=(-gpu swiftshader)
  case $ARM in
    google) mode="emu:SIMEE_RENDERER_SOURCE=prebuilt" ;;
    forkswift) mode="emu:SIMEE_RENDERER_SOURCE=fork" ;;
    lavapipe) want=lvp flags=() ;;
    stock) mode="stock:ANDROID_I_WANT_MY_TCG=yes" want="" limit=3000 flags=(-accel off -no-snapshot) ;;
    *) bench_die "unknown arm $ARM" ;;
  esac
  t0=$(now)
  if ! BOOT_TIMEOUT=$limit android_boot "$mode" "$avd" "$port" "$log" ${flags[@]+"${flags[@]}"}; then
    problem "no boot"
    bench_sample "$ARM" "warm boot, s" failed
    android_stop "$BOOT_PID" "$port"
    return 0
  fi
  bench_sample "$ARM" "warm boot, s" "$BOOT_S"
  bench_sample "$ARM" "launcher focused, s" "$(launcher_s "$serial" "$t0" 300)"
  bench_sample "$ARM" "boot: all CPU, s" "$(tree)"
  # The stock emulator is QEMU itself.
  QEMU_PID=$BOOT_PID
  [ "$ARM" = stock ] || QEMU_PID=$(pgrep -P "$BOOT_PID" -f qemu-system | head -1)
  [ -n "$QEMU_PID" ] || { problem "no QEMU child"; android_stop "$BOOT_PID" "$port"; return 0; }
  bench_sample "$ARM" "boot: emu CPU, s" "$(own "$BOOT_PID")"
  bench_sample "$ARM" "boot: QEMU CPU, s" "$(own "$QEMU_PID")"
  # What really ran: QEMU's binary, its accelerator, the renderer and the Vulkan driver.
  lib=$(awk '{ print $6 }' "/proc/$BOOT_PID/maps" | grep -iE 'gfxstream_backend|lvp|swiftshader' | sort -u | tr '\n' ' ')
  {
    echo "$BENCH_ROUND $ARM qemu: $(readlink "/proc/$QEMU_PID/exe") $(tr '\0' ' ' <"/proc/$QEMU_PID/cmdline" | grep -oE 'tcg[^ ]*|accel[ =]kvm[^ ]*' | head -2 | tr '\n' ' ')"
    echo "$BENCH_ROUND $ARM renderer: $lib"
  } >>"$evidence/facts.txt"
  case $ARM in
    google) if grep -q "renderer-fork/" <<<"$lib"; then problem "the fork is loaded: $lib"; fi ;;
    forkswift | lavapipe) grep -q "renderer-fork/" <<<"$lib" || problem "the fork isn't loaded: $lib" ;;
    *) ;;
  esac
  [ -z "$want" ] || grep -qi "$want" <<<"$lib" || problem "no $want library loaded: $lib"
  [ "$ARM" = stock ] || grep -q tcg < <(tr '\0' ' ' <"/proc/$QEMU_PID/cmdline") || problem "QEMU isn't on TCG"
  sleep "$settle"
  with_timeout "$BENCH_SIMEE" screenshot "$avd" "$evidence/$BENCH_ROUND-$ARM-launcher.png" >/dev/null 2>&1 || problem "screenshot failed"
  mark
  sleep "$window"
  since_mark idle
  # simee's display socket carries these swipes; the stock emulator has none.
  if [ "$ARM" != stock ]; then settings; fi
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
  [ "$BENCH_ROUND" != 1 ] || profile
  with_timeout "$BENCH_ADB" -s "$serial" logcat -d -b crash >"$evidence/$BENCH_ROUND-$ARM-crash.txt" 2>/dev/null
  bench_sample "$ARM" "guest crashes logged" "$(grep -cE 'FATAL EXCEPTION|Fatal signal' "$evidence/$BENCH_ROUND-$ARM-crash.txt")"
  bench_sample "$ARM" "ANRs logged" "$(sh_ logcat -d -b events | grep -c am_anr)"
  kill -0 "$BOOT_PID" 2>/dev/null || problem "emu died"
  # Does the host's frame follow the screen (#4714)?
  "$BENCH_ADB" -s "$serial" emu screenshot "$evidence/$BENCH_ROUND-$ARM-host.png" >/dev/null 2>&1
  with_timeout "$BENCH_ADB" -s "$serial" exec-out screencap -p >"$evidence/$BENCH_ROUND-$ARM-guest.png" 2>/dev/null
  android_stop "$BOOT_PID" "$port"
}
avd="bench-soft-$$"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
BENCH_ROUND=0 ARM=first
BOOT_TIMEOUT=1500 android_boot emu "$avd" "$port" "$evidence/first-emu.log" || bench_die "the first boot failed"
bench_log "first boot ${BOOT_S}s (not counted)"
sleep 90
android_stop "$BOOT_PID" "$port"
[ ! -e /dev/kvm ] || bench_die "/dev/kvm is there: this measures a host without it"
{ ls -l /dev/kvm /dev/udmabuf; id; } 2>&1 | tee -a "$evidence/facts.txt"
read -r -a order <<<"$arms"
n=${#order[@]}
start=${ARM_OFFSET:-0}
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  for i in $(seq 0 $((n - 1))); do measure "${order[$(((i + BENCH_ROUND - 1 + start) % n))]}"; done
  cp "$BENCH_SAMPLES" "$evidence/samples.tsv"
done
bench_finish "${arms// /,}" "GitHub runner, no /dev/kvm, not publishable; $(sed -n 's/^Model name: *//p' "$evidence/lscpu.txt")"
cat "$evidence/facts.txt"
[ "$bad" = 0 ] || { echo "$bad problem(s):"; cat "$evidence/problems.txt"; exit 1; }
