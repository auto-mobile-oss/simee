#!/usr/bin/env bash
# needs: a booted arm64 guest on adb, adb, python3
# Where a frame's time goes on a guest of simee's own arm64 CPU (docs/research/arm64-speed/frames.md): Settings scrolled
# under a series of variants in one boot, each with the framework's stage times, the busiest threads of the guest and of
# emu, and what `screencap` costs. Meant for a throwaway guest: it restarts adbd as root and changes settings.
#
#   scripts/soft-arm-frames.sh <serial> <out-dir>
#
# Environment: EMU_PID (emu's process, for its threads), FRAMES_VARIANTS (names, space-separated; default: all),
# FRAMES_SWIPES (swipes a variant, default 6). Writes <out-dir>/frames.txt, lines `variant key value...`:
# `STAGE` (name median-ms p90-ms max-ms), `THREAD` (cpu seconds, thread) and `HOST` for emu's, `MS` (a time).
set -uo pipefail

serial=${1:?usage: soft-arm-frames.sh <serial> <out-dir>}
out=${2:?usage: soft-arm-frames.sh <serial> <out-dir>}
adb=${ADB:-adb}
py=$(dirname "$0")/soft-arm-frames.py
swipes=${FRAMES_SWIPES:-6}
mkdir -p "$out"
result=$out/frames.txt
: >"$result"
pkg=com.android.settings

say() { echo "$*" | tee -a "$result"; }
sh_() {
  local t=$1
  shift
  timeout "$t" "$adb" -s "$serial" shell "$@" </dev/null | tr -d '\r'
}
now_ms() { date +%s%3N; }
# Every thread's stat, in the guest and in emu.
snap() {
  sh_ 300 'cat /proc/[0-9]*/task/*/stat 2>/dev/null' >"$out/guest-$1.txt"
  if [ -n "${EMU_PID:-}" ]; then cat "/proc/$EMU_PID"/task/*/stat >"$out/host-$1.txt" 2>/dev/null; fi
  head -1 /proc/stat >"$out/hostcpu-$1.txt"
}

timeout 900 "$adb" -s "$serial" wait-for-device || {
  say "FAIL adb never-answered"
  exit 1
}
timeout 120 "$adb" -s "$serial" root </dev/null >/dev/null 2>&1
sleep 5
timeout 600 "$adb" -s "$serial" wait-for-device
sh_ 60 "settings put system screen_off_timeout 2147483647; svc power stayon true; wm dismiss-keyguard; input keyevent 82"
sh_ 900 "am wait-for-broadcast-idle" >/dev/null 2>&1
sleep 60
sh_ 60 "wm size; wm density; getprop ro.hardware.egl; getprop ro.hardware.vulkan; getprop debug.hwui.renderer; getprop ro.surface_flinger.max_frame_buffer_acquired_buffers; dumpsys display | grep -m3 -iE 'fps|mode'" | sed 's/^/GUEST /' | tee -a "$result"
sh_ 60 "ps -A -T -o PID,TID,NAME" >"$out/frames-ps.txt" 2>&1
# emu's animations trim sets the scales a little after `boot completed`: wait for it (FRAMES_WAIT_TRIM=1).
if [ "${FRAMES_WAIT_TRIM:-0}" = 1 ]; then
  for _ in $(seq 30); do
    [ "$(sh_ 60 "settings get global animator_duration_scale")" = 0 ] && break
    sleep 10
  done
fi
# What HWUI was set to: a variant starts from it, not from a blank.
hwui=$(sh_ 60 "getprop debug.hwui.renderer")
say "GUEST hwui-renderer-at-start '$hwui'"
say "GUEST animation-scales-at-start $(sh_ 60 "settings get global window_animation_scale; settings get global transition_animation_scale; settings get global animator_duration_scale" | tr '\n' ' ')"

# Back to the starting state, before each variant's own change.
reset() {
  sh_ 120 "wm size reset; wm density reset; settings put global window_animation_scale 1; settings put global transition_animation_scale 1; settings put global animator_duration_scale 1; settings put global disable_window_blurs 0; setprop debug.hwui.renderer '$hwui'" >/dev/null
}
# name: what it changes in the guest, then optionally "; host: <commands>". Each is measured after a restart of Settings.
declare -A guest_of=(
  [default]=""
  [asis]=""
  [noanim]="settings put global window_animation_scale 0; settings put global transition_animation_scale 0; settings put global animator_duration_scale 0"
  [noblur]="settings put global disable_window_blurs 1"
  [size540]="wm size 540x960; wm density 240"
  [skiagl]="setprop debug.hwui.renderer skiagl"
  [skiavk]="setprop debug.hwui.renderer skiavk"
)
order="default noanim noblur size540 skiagl skiavk default"
variants=${FRAMES_VARIANTS:-$order}
variants=${variants//[,+]/ }

measure() {
  local v=$1 from
  # `asis` leaves what the boot set (emu's animations trim) alone; every other variant starts from the scales at 1.
  [ "$v" = asis ] || reset
  [ -z "${guest_of[$v]}" ] || sh_ 120 "${guest_of[$v]}" >/dev/null
  [ -z "${host_of[$v]:-}" ] || eval "${host_of[$v]}"
  sh_ 300 "am force-stop $pkg; input keyevent HOME; sleep 2; am start -W -a android.settings.SETTINGS" >/dev/null
  sleep 25
  sh_ 120 "dumpsys gfxinfo $pkg reset" >/dev/null
  snap before
  from=$(now_ms)
  local gpu_from=0
  [ -z "${EMU_LOG:-}" ] || gpu_from=$(grep -ac 'emu: gpu: .* submissions' "$EMU_LOG")
  local hostperf='' guestperf='' simp=''
  if [ "$v" = "${FRAMES_PROFILE:-default}" ] && [ -z "$profiled" ] && [ "${FRAMES_PROFILE:-}" != off ]; then
    profiled=1
    if command -v perf >/dev/null; then
      perf record -a -e cpu-clock -F 99 -o "$out/perf-frames.data" >"$out/perf-frames.log" 2>&1 &
      hostperf=$!
    fi
    # The RenderThread's own time, by symbol (the guest's simpleperf, software clock): spinning for the renderer or work.
    tid=$(sh_ 60 "p=\$(pidof $pkg); for t in /proc/\$p/task/*; do read c < \$t/comm; [ \"\$c\" = RenderThread ] && echo \${t##*/}; done" | head -1)
    if [ -n "$tid" ]; then
      guestperf=1
      sh_ 900 "simpleperf record -e cpu-clock -f 100 -t $tid --duration 40 -o /data/local/tmp/rt.data" >"$out/simpleperf-record.txt" 2>&1 &
      simp=$!
    fi
  fi
  # One shell for all swipes: a process start is seconds here, and a slow swipe keeps frames coming.
  sh_ 900 "i=0; while [ \$i -lt $swipes ]; do i=\$((i+1)); input swipe 500 1500 500 500 2500; input swipe 500 500 500 1500 2500; done" >/dev/null
  if [ -n "$hostperf" ]; then
    kill -INT "$hostperf"
    wait "$hostperf"
    {
      perf report -i "$out/perf-frames.data" --no-children --sort comm,dso 2>/dev/null | head -50
      perf report -i "$out/perf-frames.data" --no-children --sort dso,sym 2>/dev/null | head -80
    } >"$out/perf-frames.txt"
    rm -f "$out/perf-frames.data"
  fi
  if [ -n "$guestperf" ]; then
    wait "$simp"
    sh_ 600 "simpleperf report -i /data/local/tmp/rt.data --sort dso,symbol 2>&1 | head -60" >"$out/simpleperf-report.txt"
    say "$v simpleperf $(head -3 "$out/simpleperf-record.txt" | tr '\n' ' ')"
  fi
  say "$v MS swipes-$((swipes * 2)) $(($(now_ms) - from))"
  snap after
  # emu's own counts of graphics submissions and pings, 30 s at a time (-verbose), those reported while the swipes ran.
  [ -z "${EMU_LOG:-}" ] || grep -a 'emu: gpu: .* submissions' "$EMU_LOG" | tail -n +$((gpu_from + 1)) | sed "s/^/$v GPU /" | tee -a "$result"
  sh_ 300 "dumpsys gfxinfo $pkg framestats" >"$out/framestats-$v.txt"
  sh_ 60 "ps -A -T -o PID,TID,NAME" >"$out/frames-ps-$v.txt" 2>&1
  python3 -I "$py" stages "$out/framestats-$v.txt" | sed "s/^/$v /" | tee -a "$result"
  python3 -I "$py" threads "$out/guest-before.txt" "$out/guest-after.txt" 14 "$out/frames-ps-$v.txt" | sed "s/^THREAD/GUEST-THREAD/; s/^/$v /" | tee -a "$result"
  [ -z "${EMU_PID:-}" ] || python3 -I "$py" threads "$out/host-before.txt" "$out/host-after.txt" 14 | sed "s/^THREAD/HOST-THREAD/; s/^/$v /" | tee -a "$result"
  echo "$v HOSTCPU $(cat "$out/hostcpu-before.txt") ## $(cat "$out/hostcpu-after.txt")" | tee -a "$result"
}
declare -A host_of=()
profiled=
for v in $variants; do measure "$v"; done
reset

# Where a `screencap` spends its time, by symbol (user and kernel).
if [ "${FRAMES_SCREENCAP_PROFILE:-0}" = 1 ]; then
  sh_ 900 "simpleperf record -e cpu-clock -f 500 -a --duration 6 -o /data/local/tmp/sc.data >/dev/null 2>&1 & sleep 1; screencap > /dev/null; wait; simpleperf report -i /data/local/tmp/sc.data --sort comm,dso,symbol 2>&1 | head -50" >"$out/simpleperf-screencap.txt"
fi
# What a screenshot costs, in the guest and through adb.
for round in 1 2 3; do
  from=$(now_ms)
  sh_ 60 true
  say "screencap MS adb-true round $round: $(($(now_ms) - from))"
  for mode in "png:screencap -p" "raw:screencap"; do
    name=${mode%%:*} cmd=${mode#*:}
    from=$(now_ms)
    sh_ 900 "time $cmd > /data/local/tmp/s.out" >"$out/screencap-$name.txt" 2>&1
    say "screencap MS $name round $round: $(($(now_ms) - from)) with adb; guest $(tr '\n' ' ' <"$out/screencap-$name.txt"), $(sh_ 60 "stat -c %s /data/local/tmp/s.out") bytes"
  done
done
# The host's own copy of the frame, which asks the guest for nothing (FRAMES_AVD names the device, SIMEE_BIN is simee).
if [ -n "${SIMEE_BIN:-}" ] && [ -n "${FRAMES_AVD:-}" ]; then
  for round in 1 2 3; do
    for backend in native stock; do
      from=$(now_ms)
      SIMEE_ADB=native SIMEE_IN_PROCESS=1 timeout 300 "$SIMEE_BIN" call screenshot "{\"device\": \"$FRAMES_AVD\", \"backend\": \"$backend\"}" >"$out/simee-screenshot-$backend.json" 2>&1
      status=$?
      say "screenshot MS simee-$backend round $round: $(($(now_ms) - from)) status $status bytes $(wc -c <"$out/simee-screenshot-$backend.json")"
    done
  done
fi
say "end"
