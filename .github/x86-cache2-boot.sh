#!/usr/bin/env bash
# TEMPORARY: a first boot and a second one with the cache's counters, a plain one profiled, and QEMU's, on one runner.
set -uo pipefail
mkdir -p out
adb_bin=$ANDROID_HOME/platform-tools/adb
adb() { timeout 60 "$adb_bin" -s emulator-5554 "$@"; }
"$adb_bin" start-server
bad=0
# boot <name> <binary> <perf seconds> <NAME=value...> [-- emu args...]
boot() {
  local name=$1 emu=$2 secs=$3 log=out/$1.log start pid progress at vars=()
  shift 3
  while [ $# -gt 0 ] && [ "$1" != -- ]; do vars+=("$1"); shift; done
  [ $# = 0 ] || shift
  start=$(date +%s%3N)
  env "${vars[@]}" "$emu" -avd seam -port 5554 -cores 1 "$@" -no-audio -verbose -show-kernel -logcat-output "out/$name.logcat" >"$log" 2>&1 &
  pid=$!
  [ "$secs" = 0 ] || perf record -q -F 499 -e cpu-clock -p $pid -o "out/$name.data" -- sleep "$secs" >/dev/null 2>&1 &
  for _ in $(seq 1 3000); do
    kill -0 $pid 2>/dev/null || break
    ! grep -q '^emu: boot completed in' "$log" || break
    sleep 0.2
  done
  echo "=================== $name: ${vars[*]} $*"
  if grep -q '^emu: boot completed in' "$log"; then
    echo "$name: completed after $(($(date +%s%3N) - start)) ms"
    progress=$(adb shell 'logcat -b events -d | grep boot_progress' | sed 's/.* I boot/boot/')
    echo "$progress"
  else
    echo "$name: NOT completed after $(($(date +%s%3N) - start)) ms"
    grep -v '^cache2' "$log" | tail -n 40 | cut -c1-300
    progress=
    bad=1
  fi
  kill -INT $pid 2>/dev/null
  wait $pid
  grep -a "panicked\|Counters\|software mode\|guest CPU" "$log" | cut -c1-500 | head -8
  at=$(sed -n 's/^boot_progress_start: *\([0-9]*\).*/\1/p' <<<"$progress" | head -1)
  at=$(((${at:-40000} + 9999) / 10000 * 10))
  grep -a "^cache2 $at s:" "$log"
  grep -a '^cache2 end:' "$log"
  echo "crashes in logcat: $(grep -acE 'F DEBUG  *: \*\*\*|FATAL EXCEPTION' "out/$name.logcat")"
  if [ "$secs" != 0 ]; then
    echo "== $name: profile of the first $secs s"
    perf report -i "out/$name.data" --sort comm,dso --percent-limit 0.3 --stdio 2>/dev/null | grep -v '^#' | grep . | head -12
    perf report -i "out/$name.data" --comm vcpu0 --sort sym --percent-limit 0.3 --stdio 2>/dev/null | grep -v '^#' | grep . | sed 's/  *$//' | cut -c1-150 | head -70
    rm -f "out/$name.data"
  fi
}
none=EMU_QEMU=/nonexistent/qemu-system-x86_64
soft=(EMU_X86_BOARD=native EMU_X86_CPU=soft $none)
boot first out-bin/count 0 "${soft[@]}"
[ $bad = 0 ] || exit 1
boot count out-bin/count 0 "${soft[@]}"
boot base out-bin/base 40 "${soft[@]}"
boot qemu out-bin/base 0 EMU_X86_BOARD=qemu -- -accel off
exit $bad
