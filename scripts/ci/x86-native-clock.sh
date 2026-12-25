#!/usr/bin/env bash
# The guest clock on simee's own x86 board on KVM (`EMU_X86_BOARD=native`, #4824).
#
#   scripts/ci/x86-native-clock.sh <emu> <adb> <avd> <output dir>
#
# Boots the AVD, then freezes, steps and rates its clock through the console while a program in the
# guest compares every CPU's readings of four clocks. Fails when a clock goes backwards on or between
# CPUs, a frozen guest's time moves, a timer an hour ahead doesn't fire after an hour's step, a rate
# isn't kept, the clocks drift apart, or the guest's kernel complains.
set -euo pipefail
emu=${1:?emu} adb_bin=${2:?adb} avd=${3:?avd} out=${4:?output dir}
mkdir -p "$out"
export EMU_X86_BOARD=native
# A path that can't run: the native board must not look for QEMU.
export EMU_QEMU=/nonexistent/qemu-system-x86_64
port=5554
adb() { timeout 60 "$adb_bin" -s "emulator-$port" "$@"; }
bad=0
check() { # check <what> <measured> <least> <most>
  if [ "$2" -ge "$3" ] && [ "$2" -le "$4" ]; then
    echo "ok   $1: $2 ($3 to $4)" | tee -a "$out/report.txt"
  else
    echo "::error::$1: $2, not $3 to $4" | tee -a "$out/report.txt"
    bad=1
  fi
}
host_ms() { date +%s%3N; }
clock() {
  local reply
  reply=$(adb emu clock "$@" | tr -d '\r')
  echo "clock $*: $(head -n -1 <<<"$reply" | tr '\n' ' ')" >>"$out/clock.txt"
  if [[ $reply == *KO* ]]; then
    echo "::error::clock $*: $reply"
    exit 1
  fi
}
# In the guest: milliseconds since its boot.
up_ms() { adb shell cat /proc/uptime | awk '{print int($1 * 1000)}'; }

cat >"$out/clocks.c" <<'C'
// A thread per CPU reads each clock after the newest reading any CPU has published, so a smaller one
// went backwards. Ends when the file argv[1] appears; prints the readings, the backward ones, the
// worst of them in ns, and how far each clock moved in ms.
#define _GNU_SOURCE
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdio.h>
#include <time.h>
#include <unistd.h>
static const clockid_t ids[] = {CLOCK_MONOTONIC, CLOCK_MONOTONIC_RAW, CLOCK_BOOTTIME, CLOCK_REALTIME};
static const char *names[] = {"monotonic", "raw", "boottime", "realtime"};
#define N 4
static _Atomic long long newest[N], back[N], worst[N], reads;
static long long first[N];
static atomic_int done;
static long long now(int c) {
  struct timespec t;
  clock_gettime(ids[c], &t);
  return t.tv_sec * 1000000000LL + t.tv_nsec;
}
static void *run(void *cpu) {
  cpu_set_t set;
  CPU_ZERO(&set);
  CPU_SET((long)cpu, &set);
  sched_setaffinity(0, sizeof set, &set);
  while (!done) {
    for (int c = 0; c < N; c++) {
      long long seen = newest[c], t = now(c);
      if (t < seen) {
        back[c]++;
        long long w = worst[c];
        while (seen - t > w && !atomic_compare_exchange_weak(&worst[c], &w, seen - t)) {}
      }
      while (t > seen && !atomic_compare_exchange_weak(&newest[c], &seen, t)) {}
      reads++;
    }
    // Leave the CPU idle at times, so its timer is armed when the clock changes.
    if (reads % 1024 < N) usleep(1000);
  }
  return 0;
}
int main(int argc, char **argv) {
  if (argc != 2) return 2;
  long cpus = sysconf(_SC_NPROCESSORS_ONLN);
  pthread_t threads[64];
  for (int c = 0; c < N; c++) newest[c] = first[c] = now(c);
  for (long i = 0; i < cpus; i++) pthread_create(&threads[i], 0, run, (void *)i);
  while (access(argv[1], F_OK)) usleep(20000);
  done = 1;
  for (long i = 0; i < cpus; i++) pthread_join(threads[i], 0);
  for (int c = 0; c < N; c++)
    printf("%s back %lld worst_ns %lld moved_ms %lld\n", names[c], back[c], worst[c], (newest[c] - first[c]) / 1000000);
  printf("reads %lld cpus %ld\n", reads, cpus);
}
C
cc -O2 -static -pthread -o "$out/clocks" "$out/clocks.c"

"$adb_bin" start-server
"$emu" -avd "$avd" -port "$port" -no-audio -verbose >"$out/emu.log" 2>&1 &
pid=$!
trap 'kill -INT "$pid" 2>/dev/null || true; wait "$pid" || true' EXIT
for _ in $(seq 1 900); do
  ! grep -q '^emu: boot completed in' "$out/emu.log" || break
  kill -0 "$pid" 2>/dev/null || { echo "::error::emu exited before the boot completed" && exit 1; }
  sleep 0.2
done
grep -q '^emu: boot completed in' "$out/emu.log" || { echo "::error::the boot didn't complete in 180 s" && exit 1; }
adb root >/dev/null || true
for _ in $(seq 1 50); do
  [ "$(adb shell id -u 2>/dev/null | tr -d '\r')" != 0 ] || break
  sleep 0.2
done
adb push "$out/clocks" /data/local/tmp/clocks >/dev/null
adb shell 'rm -f /data/local/tmp/stop /data/local/tmp/set /data/local/tmp/hour; cat /sys/devices/system/clocksource/clocksource0/current_clocksource' | tee "$out/clocksource.txt"
clock status
grep -q 'applied=yes' "$out/clock.txt" || { echo "::error::the clock isn't bound: $(cat "$out/clock.txt")" && exit 1; }
"$adb_bin" -s "emulator-$port" shell '/data/local/tmp/clocks /data/local/tmp/stop' >"$out/clocks.txt" &
reader=$!
sleep 2

before=$(up_ms)
clock freeze
sleep 5
clock resume
check "guest ms over a 5 s freeze" $(($(up_ms) - before)) 0 1500

adb shell 'nohup sh -c "touch /data/local/tmp/set; sleep 3600; touch /data/local/tmp/hour" >/dev/null 2>&1 &'
# The hour counts from when the sleep starts, which can be after adb returns.
# shellcheck disable=SC2016 # The guest's shell expands it.
adb shell 'for i in $(seq 100); do [ ! -e /data/local/tmp/set ] || break; sleep 0.1; done; sleep 1'
before=$(up_ms) from=$(host_ms)
clock step 1h
check "host ms an hour's step took" $(($(host_ms) - from)) 0 8000
check "guest ms over an hour's step" $(($(up_ms) - before)) 3600000 3612000
fired=0
for _ in $(seq 1 25); do
  if adb shell '[ -e /data/local/tmp/hour ]'; then fired=1 && break; fi
  sleep 0.2
done
check "a timer an hour ahead fired" "$fired" 1 1

# How many the kernel's log holds now. The lines are kept: a later step's messages push them out of that log.
# RCU's own are counted apart, over all the steps. A step is 256 jumps some 14 ms apart (5.6 minutes
# each for a day), so what a CPU is in the middle of can look minutes old.
faults='soft lockup|hard lockup|clocksource.*(unstable|skew)|hung_task|backwards'
complaints() {
  adb shell dmesg >"$out/dmesg-now.txt"
  grep -iE 'rcu.*stall' "$out/dmesg-now.txt" | grep -vxFf "$out/rcu.txt" >"$out/rcu-now.txt" || true
  cat "$out/rcu-now.txt" >>"$out/rcu.txt"
  ! grep -qv rcu_tasks "$out/rcu-now.txt" || echo step >>"$out/rcu-steps.txt"
  grep -iE "$faults" "$out/dmesg-now.txt" >"$out/complaints-now.txt" || true
  if [ -s "$out/complaints-now.txt" ]; then
    tee -a "$out/complaints.txt" <"$out/complaints-now.txt" >&2
    cp "$out/dmesg-now.txt" "$out/dmesg-complaint.txt"
  fi
  grep -c . "$out/complaints-now.txt" || true
}
: >"$out/rcu.txt"
: >"$out/rcu-steps.txt"
check "complaints from the guest's kernel after an hour's step" "$(complaints)" 0 0
# Jumps longer than the kernel's lockup detectors wait: they are told the host stopped them.
# Five times: a CPU caught in its timer interrupt, about to arm its next timer, is a matter of luck.
# Without Android's framework, which restarts itself, or the device, after jumps of minutes (#5037).
adb shell stop
for day in 1 2 3 4 5; do
  from=$(host_ms)
  clock step 24h
  check "host ms day $day's step took" $(($(host_ms) - from)) 0 12000
  check "complaints from the guest's kernel after day $day's step" "$(complaints)" 0 0
done

clock rate 10
from=$(host_ms)
adb shell sleep 40
check "host ms for 40 guest seconds at rate 10" $(($(host_ms) - from)) 3500 6000
clock rate 0.25
from=$(host_ms)
adb shell sleep 2
check "host ms for 2 guest seconds at rate 0.25" $(($(host_ms) - from)) 7500 10500
clock rate 1
from=$(host_ms) before=$(up_ms)
adb shell sleep 5
check "guest ms over 5 s at real time, less the host's" $(($(up_ms) - before - $(host_ms) + from)) -400 400

# What a script does to a device: many changes, one after the other.
for _ in $(seq 1 20); do
  clock freeze
  clock step 250ms
  clock resume
done
clock status
adb shell touch /data/local/tmp/stop
wait "$reader"
tee -a "$out/report.txt" <"$out/clocks.txt"
while read -r name _ back _ worst _ moved; do
  [ "$name" != reads ] || continue
  # Android sets the wall clock itself, so that one may step back.
  [ "$name" = realtime ] || check "$name readings that went backwards (worst $worst ns)" "$back" 0 0
  [ -n "${base:-}" ] || base=$moved
  [ "$name" = realtime ] || check "ms $name moved away from the monotonic clock" $((moved - base)) -50 50
done <"$out/clocks.txt"

check "complaints from the guest's kernel" "$(complaints)" 0 0
cp "$out/dmesg-now.txt" "$out/dmesg.txt"
tee -a "$out/report.txt" <"$out/rcu.txt"
# RCU's tasks detector has no way to hear that the host stopped the guest, so its lines aren't counted. The
# CPU detector has one, and still misses it now and then (10 steps in 240, 2026-12-25, up to 2 in a run). More
# than half of these six steps says the guest isn't told.
check "steps in which RCU saw a CPU stall" "$(grep -c . "$out/rcu-steps.txt" || true)" 0 3

console="${ANDROID_AVD_HOME:?}/$avd.avd/simee/console.log"
from=$(host_ms)
# adb waits for the device to go away, which a guest that is already shutting down may not tell it.
adb reboot || echo "adb reboot didn't return: $?"
for _ in $(seq 1 600); do
  [ "$(grep -c '^emu: boot completed in' "$out/emu.log")" -lt 2 ] || break
  kill -0 "$pid" 2>/dev/null || { echo "::error::emu exited in the reboot" && exit 1; }
  sleep 0.2
done
cp "$console" "$out/console.log"
boots=$(grep -c '^emu: boot completed in' "$out/emu.log")
echo "the reboot took $(($(host_ms) - from)) ms"
[ "$boots" = 2 ] || tail -40 "$out/console.log"
check "boots completed" "$boots" 2 2
clock status
lead=$(tail -n 1 "$out/clock.txt" | sed -n 's/.*lead_ns=\(-\{0,1\}[0-9]*\).*/\1/p')
check "ns the clock leads after a reboot" "$lead" -1000000 1000000
exit "$bad"
