#!/usr/bin/env bash
# Boot one AVD and measure it, the same way for simee and the stock emulator, so results compare.
#
#   scripts/android-bench.sh <label> <avd> [emu|stock|stock-gpu] [extra args...]   -> one key=value line, also in bench/<label>.result
#
# Metrics: seconds to `adb device` and to sys.boot_completed; median latency of common adb shell
# calls (9 runs of `echo`, 3 of the others); guest CPU microbenchmarks (median of 5 runs); the
# emulator process's peak RSS. The shell times are to the millisecond: rounded to 0.01 s, an `echo`
# of 0.02 s was over the 10% noise budget one step later (#5426). Runs with a stripped environment
# (no Java on PATH). Stops the instance it started, by PID.
#
# Telling a starved run from a slow emulator: `cpu_s` is the emulator's CPU-seconds (user + sys,
# whole process tree) at boot, `vcpu0_runs` (emu only, from its -verbose line at boot) how many
# times vCPU0 entered the guest by then, and `load1_start`/`load1_boot` the host's 1-minute load
# at launch and at boot. A host with more runnable threads than CPUs starves the guest's vCPU
# threads: `load_starved=yes` when either load is above the CPU count. Keep those runs out of medians.
# A run can be starved at a load that looks fine, so `vcpu0_starved` (yes, no or n/a) compares
# `vcpu0_runs` with the median of the other results in bench/ of the same kind, `boot=` (BENCH_BOOT:
# first or warm; a first boot differs several-fold) and `group=` (BENCH_GROUP, default the AVD),
# by scripts/android-bench-summary.sh. `starved=yes` is either rule; `load_starved` is the load rule.
# `stop_s` is seconds from the console's `kill` to the process exiting (`stop_overran=yes` when
# emu printed that its shutdown overran and it exited anyway). `state=wrong-renderer`, with exit 1,
# is a boot on which emu said it runs Google's renderer in place of simee's own: not a result.
# `stock` is the SDK emulator with no -gpu (on a Mac 37.2.13 then draws on the CPU, #5426);
# `stock-gpu` adds -gpu host, and is `wrong-renderer` too unless its log says it drew on the host GPU.
# `renderer=` is what the emulator's log says it ran (spaces as _; bench/renderer-log.sh).
# BENCH_EMU=PATH measures that emu, already signed, and builds nothing. BENCH_RENDERER=LIB64 has emu load
# that lib64 (-renderer); a boot whose log doesn't name it is `wrong-renderer`.
set -uo pipefail
label=${1:?usage: scripts/android-bench.sh <label> <avd> [emu|stock|stock-gpu] [args...]}
avd=${2:?avd}; kind=${3:-emu}; shift $(( $# >= 3 ? 3 : $# ))
repo=$(cd "$(dirname "$0")/.." && pwd)
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
adb="$sdk/platform-tools/adb"
out="$repo/bench"; mkdir -p "$out"
port=${PORT:-5600}; serial="emulator-$port"
own=()
# shellcheck source=bench/renderer-log.sh
. "$repo/scripts/bench/renderer-log.sh"
case "$kind" in
  emu) if [ -n "${BENCH_EMU:-}" ]; then bin=$BENCH_EMU; else
       (cd "$repo" && cargo build -q --release -p simee-emu) || exit 1
       [ "$(uname -s)" = Darwin ] && codesign -s - -f --entitlements "$repo/scripts/hypervisor.entitlements" "$repo/target/release/emu" 2>/dev/null
       bin="$repo/target/release/emu"; fi; own=(-verbose -profile full)
       [ -z "${BENCH_RENDERER:-}" ] || own+=(-renderer "$BENCH_RENDERER") ;;
  stock) bin="$sdk/emulator/emulator" ;;
  stock-gpu) bin="$sdk/emulator/emulator"; own=(-gpu host) ;;
  *) echo "kind must be emu, stock or stock-gpu" >&2; exit 2 ;;
esac
# Wall-clock seconds with sub-second precision. One perl start (a few ms, no python) per reading,
# and readings are taken only at events (start, adb up, boot), never once per poll.
now() { perl -MTime::HiRes=time -e 'printf "%.3f\n", time'; }
since() { awk -v a="$(now)" -v b="$1" -v d="${2:-1}" 'BEGIN { printf "%.*f\n", d, a - b }'; }
load1() { if [ -r /proc/loadavg ]; then cut -d' ' -f1 /proc/loadavg; else sysctl -n vm.loadavg | awk '{print $2}'; fi; }
ncpu=$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu)
l0=$(load1)
t0=$(now)
# emu's own switches (EMU_RENDERER_GL=1, EMU_GUEST_EGL=...) and SIMEE_RENDERER_SOURCE pass through, for A/B runs.
emu_env=()
while IFS= read -r kv; do emu_env+=("$kv"); done < <(env | grep -e '^EMU_' -e '^SIMEE_RENDERER_SOURCE=.' || true)
env -i HOME="$HOME" USER="${USER:-$(id -un)}" TMPDIR="${TMPDIR:-/tmp}" PATH="/usr/bin:/bin:/usr/sbin:/sbin" ANDROID_HOME="$sdk" ANDROID_SDK_ROOT="$sdk" \
  ${ANDROID_AVD_HOME:+ANDROID_AVD_HOME="$ANDROID_AVD_HOME"} ${emu_env[@]+"${emu_env[@]}"} \
  "$bin" -avd "$avd" -port "$port" -no-window -no-audio -no-boot-anim -no-snapshot-save ${own[@]+"${own[@]}"} "$@" > "$out/$label.log" 2>&1 &
pid=$!
# Interrupted (a caller's deadline, Ctrl-C): stop the emulator, by PID, before going.
interrupted() {
  trap - INT TERM
  "$adb" -s "$serial" emu kill >/dev/null 2>&1
  for _ in $(seq 1 100); do kill -0 "$pid" 2>/dev/null || exit 130; sleep 0.1; done
  kill "$pid" 2>/dev/null
  for _ in $(seq 1 100); do kill -0 "$pid" 2>/dev/null || exit 130; sleep 0.1; done
  kill -KILL "$pid" 2>/dev/null
  exit 130
}
trap interrupted INT TERM
# CPU-seconds of the emulator's process tree (the stock launcher execs a qemu child).
cpu_s() { ps -o time= -p "$pid" $(pgrep -P "$pid") 2>/dev/null | awk -F: '{ s += (NF == 3) ? $1*3600 + $2*60 + $3 : $1*60 + $2 } END { printf "%.1f", s }'; }
deadline=$(( SECONDS + ${BOOT_TIMEOUT:-600} )); state=timeout; t_adb=""; t_line=""; rss=0; tick=0
# The peak so far of the process tree's resident sizes.
sample_rss() { local r; r=$(ps -o rss= -p "$pid" $(pgrep -P "$pid") 2>/dev/null | awk '{ s += $1 } END { print s + 0 }'); if [ "$r" -gt "$rss" ]; then rss=$r; fi; }
# Poll every POLL seconds (default 0.15), so a sub-second win shows. Per poll: a builtin liveness
# check and a grep of emu's log for its own `emu: boot completed in X s` line (emu only); adb is
# asked about the device until it's up, and about sys.boot_completed on each poll for the stock
# emulator (which prints nothing) or once the log line has appeared (to confirm it). Peak RSS is
# sampled about once a second, not every poll, and once more when the wait ends: emu's grows
# fastest near the end of a warm boot, so without that reading the peak depended on how long before
# the end the last sample fell (#5426).
while [ "$SECONDS" -lt "$deadline" ]; do
  kill -0 $pid 2>/dev/null || { state=exited; break; }
  tick=$((tick + 1))
  [ $((tick % 7)) -eq 1 ] && sample_rss
  [ -z "$t_adb" ] && "$adb" -s "$serial" get-state 2>/dev/null | grep -q device && t_adb=$(since "$t0")
  if [ "$kind" != emu ] || [ -n "$t_line" ] || [ $((tick % 14)) -eq 0 ] || { grep -q 'emu: boot completed in' "$out/$label.log" 2>/dev/null && t_line=$(since "$t0" 2); }; then
    [ "$("$adb" -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ] && { state=booted; break; }
  fi
  sleep "${POLL:-0.15}"
done
t_boot=$(since "$t0")
sample_rss
wrong=$(emu_not_simees_renderer "$out/$label.log" 2>/dev/null) && {
  state=wrong-renderer
  echo "android-bench.sh: $label didn't run simee's renderer: $wrong" >&2
}
[ "$kind" = emu ] && [ -n "${BENCH_RENDERER:-}" ] && [ "$state" = booted ] && wrong=$(emu_not_renderer "$out/$label.log" "$BENCH_RENDERER") && {
  state=wrong-renderer
  echo "android-bench.sh: $label didn't load $BENCH_RENDERER: $wrong" >&2
}
[ "$kind" = stock-gpu ] && [ "$state" = booted ] && wrong=$(stock_gpu_wrong "$out/$label.log") && {
  state=wrong-renderer
  echo "android-bench.sh: $label didn't draw on the host GPU: $wrong" >&2
}
renderer=$(log_renderer "$out/$label.log" | tr ' ' '_')
cpu_boot=$(cpu_s); l1=$(load1)
# emu's own figure (seconds from its start to the guest's boot event), when it printed one.
emu_s=$(sed -n 's/.*emu: boot completed in \([0-9.]*\)s.*/\1/p' "$out/$label.log" 2>/dev/null | head -1)
# vCPU0's guest entries at boot: the sum of its exit counters on emu's -verbose line.
runs0=$(sed -n 's/^emu: at boot completed: *vcpu0: //p' "$out/$label.log" 2>/dev/null | head -1 | tr ' ' '\n' | awk -F= 'NF == 2 { s += $2; n++ } END { if (n) print s }')
starved=$(awk -v a="$l0" -v b="$l1" -v n="$ncpu" 'BEGIN { print (a > n || b > n) ? "yes" : "no" }')
lat() { local s; s=$(now); "$adb" -s "$serial" shell "$@" >/dev/null 2>&1; since "$s" 3; }
# The median of N runs (N odd) of one adb shell call, in seconds to the millisecond.
med() { local n=$1 i; shift; for ((i = 0; i < n; i++)); do lat "$@"; done | sort -n | sed -n "$(( (n + 1) / 2 ))p"; }
m=""
if [ -n "$t_adb" ]; then
  m="echo=$(med 9 echo hi) getprop=$(med 3 getprop ro.build.version.sdk)"
  m+=" loop100k=$(med 5 'i=0; while [ $i -lt 100000 ]; do i=$((i+1)); done')"
  m+=" md5x4=$(med 5 'for j in 1 2 3 4; do (dd if=/dev/zero bs=1048576 count=64 2>/dev/null | md5sum >/dev/null) & done; wait')"
  [ "$state" = booted ] && m+=" pm_list=$(med 3 pm list packages) am_start_W=$(med 3 am start -W -n com.android.settings/.Settings)"
fi
# Stop: the console's kill, then SIGTERM by PID if it is still up after STOP_WAIT seconds (15).
ts=$(now); "$adb" -s "$serial" emu kill >/dev/null 2>&1
stop_by=$(( SECONDS + ${STOP_WAIT:-15} ))
while kill -0 $pid 2>/dev/null && [ "$SECONDS" -lt "$stop_by" ]; do sleep 0.1; done
t_stop=$(since "$ts")
kill $pid 2>/dev/null; wait $pid 2>/dev/null
overran=no; grep -q '^emu: shutdown took over' "$out/$label.log" 2>/dev/null && overran=yes
line="label=$label kind=$kind avd=$avd boot=${BENCH_BOOT:-} group=${BENCH_GROUP:-} state=$state adb_s=${t_adb:-} boot_s=$t_boot emu_boot_s=${emu_s:-} log_line_s=${t_line:-} peak_rss_mb=$((rss / 1024))"
line+=" cpu_s=$cpu_boot vcpu0_runs=${runs0:-} load1_start=$l0 load1_boot=$l1 load_starved=$starved $m stop_s=$t_stop stop_overran=$overran renderer=$renderer"
# The vCPU0 rule: this run against the other results on disk, whose own file is not one of them.
others=()
for f in "$out"/*.result; do [ -e "$f" ] && [ "$f" != "$out/$label.result" ] && others+=("$f"); done
echo "$line" > "$out/.$label.new"
verdict=$("$repo/scripts/android-bench-summary.sh" ${others[@]+"${others[@]}"} "$out/.$label.new" 2>/dev/null | sed -n "s/^$label .* verdict=//p" | tail -1)
rm -f "$out/.$label.new"
case "${verdict:-n/a}" in starved) v0=yes ;; ok) v0=no ;; *) v0=n/a ;; esac
[ "$v0" = yes ] && starved=yes
line=${line/ load_starved=/ starved=$starved vcpu0_starved=$v0 load_starved=}
echo "$line" | tee "$out/$label.result"
[ "$state" != wrong-renderer ]
