#!/usr/bin/env bash
# needs: binder, adb, passt, skopeo, uidmap, an unprivileged user, and emu built
# What Android costs in simee's container on this host (#210): seconds to `boot_completed` (the first boot, which
# unpacks the image, then boots with empty data and with the data kept), the memory and settled CPU of the container's
# control group, and, with an `app-work` binary, scripts/soft-arm-apps.sh's app starts, work and frame times, the
# same script the software CPU runs (docs/research/arm64-translator.md), so that the two compare on one runner type.
#
#   scripts/container-bench.sh <emu> <out-dir> [<app-work>]
#
# Env: BOOTS (pairs of boots, default 3), EMU_ARGS (more arguments to emu, such as `-gpu lavapipe`), TAG (names this
# variant in the results), SETTLE (seconds to wait before the CPU window, default 60). Writes <out-dir>/bench.txt, one
# `key value...` a line, and the apps script's own files. Not a benchmark on its own: the numbers are a shared runner's.
set -uo pipefail
emu=$(realpath "${1:?usage: container-bench.sh <emu> <out-dir> [<app-work>]}")
out=$(realpath -m "${2:?usage: container-bench.sh <emu> <out-dir> [<app-work>]}")
work_bin=${3:-}
boots=${BOOTS:-3}
tag=${TAG:-run}
settle=${SETTLE:-60}
port=5560 serial=emulator-5560
mkdir -p "$out"
result=$out/bench.txt
: >"$result"
say() { echo "$*" | tee -a "$result"; }
now_ms() { date +%s%3N; }

export SIMEE_IMAGE_TIMING=1 # the first boot says what preparing the image took
home=$(mktemp -d)           # closed to other users, as a home directory
export ANDROID_HOME=$home/sdk ANDROID_AVD_HOME=$home/avd
unset ANDROID_SDK_ROOT
mkdir -p "$ANDROID_HOME" "$ANDROID_AVD_HOME"
avd=$ANDROID_AVD_HOME/bench.avd
pid=''
cleanup() {
  [ -z "$pid" ] || kill -INT "$pid" 2>/dev/null
  cp "$avd/simee/container.log" "$out/container.log" 2>/dev/null
}
trap cleanup EXIT

say "HOST $(uname -r) $(uname -m) cpus $(nproc) mem_kb $(awk '/MemTotal/ {print $2}' /proc/meminfo) page $(getconf PAGESIZE)"
say "HOST binder-module $(modinfo -n binder_linux 2>/dev/null || echo none) $(grep -c binder /proc/filesystems) in /proc/filesystems"
say "HOST cpu $(lscpu | sed -n 's/^Model name: *//p' | head -1) tag $tag"

"$emu" -create-avd bench -backend container -lcd 720x1280@320 >/dev/null || {
  say "FAIL create-avd"
  exit 1
}
# shellcheck disable=SC2206 # EMU_ARGS is words
extra=(${EMU_ARGS:-})

# One boot. $1 names it, $2 is `wipe` for empty data. Prints nothing; says BOOT lines. The process is left running.
boot() {
  local name=$1 wipe=$2 from launched='' booted='' shown='' resumed=''
  local args=(-avd bench -backend container -container-pull -memory 4096 -cores 4 -port "$port" -verbose "${extra[@]}")
  [ "$wipe" = wipe ] && args+=(-wipe-data)
  from=$(now_ms)
  "$emu" "${args[@]}" >"$out/launcher-$name.txt" 2>&1 &
  pid=$!
  # STACKS=<process>: where that process's threads are, three times a second apart, from 3 s after it starts (what it waits for in the boot).
  if [ -n "${STACKS:-}" ] && [ "$name" = warm-1 ]; then
    (
      until [ -n "$(timeout 5 adb -s "$serial" shell pidof "$STACKS" 2>/dev/null | tr -d '\r')" ]; do sleep 0.1; done
      target=$(timeout 5 adb -s "$serial" shell pidof "$STACKS" | tr -d '\r')
      sleep 3
      for k in 1 2 3; do
        timeout 20 adb -s "$serial" shell "su 0 debuggerd -b $target; su 0 kill -3 $target" >"$out/stack-$k.txt" 2>&1
        sleep 1
      done
    ) &
  fi
  while kill -0 "$pid" 2>/dev/null; do
    if [ -z "$launched" ] && grep -q 'on emulator-' "$out/launcher-$name.txt"; then launched=$(($(now_ms) - from)); fi
    if [ -n "$launched" ] && [ "$(timeout 5 adb -s "$serial" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then
      booted=$(($(now_ms) - from))
      break
    fi
    [ $(($(now_ms) - from)) -gt 400000 ] && break
    sleep 0.2
  done
  if [ -z "$booted" ]; then
    say "FAIL boot $name (launched ${launched:-never} ms)"
    tail -30 "$out/launcher-$name.txt"
    return 1
  fi
  # The launcher in front: what a user sees is the home screen, not the boot property.
  for _ in $(seq 400); do
    resumed=$(timeout 10 adb -s "$serial" shell dumpsys activity activities 2>/dev/null | grep -m1 ResumedActivity)
    if [[ ${resumed,,} == *launcher* ]]; then
      shown=$(($(now_ms) - from))
      break
    fi
    sleep 0.25
  done
  # Where the boot's time went, by the guest's own clock (ms since the kernel's, here the container's init's start).
  timeout 30 adb -s "$serial" logcat -d -b events 2>/dev/null | tr -d '\r' | sed -n 's/.*\(boot_progress_[a-z_]*\): \([0-9]*\).*/PHASE '"$name"' \1 \2/p' >>"$result"
  timeout 30 adb -s "$serial" shell getprop 2>/dev/null | tr -d '\r' | sed -n 's/^\[ro.boottime.\(.*\)\]: \[\(.*\)\]/BOOTTIME '"$name"' \1 \2/p' >>"$result"
  [ -z "${STACKS:-}" ] || [ "$name" != warm-1 ] || timeout 30 adb -s "$serial" shell 'su 0 sh -c "cat /data/anr/anr_*" 2>/dev/null' >"$out/stack-anr.txt" 2>&1
  [ "$name" != warm-1 ] || timeout 30 adb -s "$serial" shell getprop >"$out/getprop-$name.txt" 2>&1
  [ "$name" != warm-1 ] || timeout 60 adb -s "$serial" logcat -d -b all -v threadtime >"$out/logcat-$name.txt" 2>&1
  say "BOOT $name launched_ms $launched boot_completed_ms $booted home_ms ${shown:-never}"
}

# Where the container's own control group is, and what it used.
group_dir() { find /sys/fs/cgroup -type d -name "simee-container-$pid-*.scope" -print -prune | head -1; }
mem() {
  local g
  g=$(group_dir)
  [ -n "$g" ] || {
    say "FAIL no control group"
    return
  }
  say "MEM $1 current_mb $(($(cat "$g/memory.current") / 1048576)) peak_mb $(($(cat "$g/memory.peak" 2>/dev/null || echo 0) / 1048576)) anon_mb $(($(sed -n 's/^anon //p' "$g/memory.stat") / 1048576)) file_mb $(($(sed -n 's/^file //p' "$g/memory.stat") / 1048576)) shmem_mb $(($(sed -n 's/^shmem //p' "$g/memory.stat") / 1048576))"
}
cpu_usec() { sed -n 's/^usage_usec //p' "$(group_dir)/cpu.stat"; }
stop() {
  timeout 20 adb -s "$serial" emu kill >/dev/null 2>&1
  for _ in $(seq 100); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  kill -INT "$pid" 2>/dev/null
  wait "$pid" 2>/dev/null
  pid=''
}

adb start-server >/dev/null 2>&1
# The first boot ever: the image is unpacked from its download, a page cache that has never held it.
boot first-ever wipe || exit 1
mem first-ever
stop

# Empty data and kept data, alternated, so a slow minute of the host lands on both.
for i in $(seq "$boots"); do
  boot "cold-$i" wipe || exit 1
  stop
  boot "warm-$i" keep || exit 1
  if [ "$i" = "$boots" ]; then break; fi
  stop
done

# The last boot is measured while it sits: memory, and the CPU it uses once settled.
mem boot
sleep "$settle"
from=$(cpu_usec)
t0=$(now_ms)
sleep "${WINDOW:-60}"
used=$(($(cpu_usec) - from))
span=$(($(now_ms) - t0))
say "CPU settled container_cores $(awk -v u="$used" -v s="$span" 'BEGIN { printf "%.3f", u / (s * 1000) }') over_ms $span after $settle s"
mem settled
timeout 60 adb -s "$serial" shell "top -b -n 1 -m 12 -o %CPU,RES,ARGS" 2>/dev/null | tr -d '\r' | sed 's/^/TOP /' >>"$result"

if [ -n "$work_bin" ]; then
  ADB=adb EMU_LOG="$out/launcher-warm-$boots.txt" scripts/soft-arm-apps.sh "$serial" "$work_bin" "$out/apps" || say "FAIL apps script"
  mem after-apps
  g=$(group_dir)
  say "MEM peak-after-apps_mb $(($(cat "$g/memory.peak" 2>/dev/null || echo 0) / 1048576))"
fi
stop
say "END"
