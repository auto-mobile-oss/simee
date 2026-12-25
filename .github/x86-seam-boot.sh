#!/usr/bin/env bash
# A first boot of the AVD `seam` with one vCPU, then second boots in every variant on the same runner, timed.
set -uo pipefail
mkdir -p out
adb_bin=$ANDROID_HOME/platform-tools/adb
adb() { timeout 60 "$adb_bin" -s emulator-5554 "$@"; }
"$adb_bin" start-server
bad=0
# boot <name> <perf seconds> <NAME=value...> [-- emu args...]
boot() {
  local name=$1 secs=$2 log=out/$1.log start pid vars=()
  shift 2
  while [ $# -gt 0 ] && [ "$1" != -- ]; do vars+=("$1"); shift; done
  [ $# = 0 ] || shift
  start=$(date +%s%3N)
  env "${vars[@]}" target/dist/emu -avd seam -port 5554 -cores 1 "$@" -no-audio -verbose -show-kernel -logcat-output "out/$name.logcat" >"$log" 2>&1 &
  pid=$!
  [ "$secs" = 0 ] || perf record -q -F 499 -e cpu-clock -p $pid -o "out/$name.data" -- sleep "$secs" >/dev/null 2>&1 &
  for _ in $(seq 1 2400); do
    kill -0 $pid 2>/dev/null || break
    ! grep -q '^emu: boot completed in' "$log" || break
    sleep 0.2
  done
  echo "=================== $name: ${vars[*]} $*"
  if grep -q '^emu: boot completed in' "$log"; then
    echo "$name: completed after $(($(date +%s%3N) - start)) ms"
    adb shell 'logcat -b events -d | grep boot_progress; nproc' | sed 's/.* I boot/boot/'
  else
    echo "$name: NOT completed after $(($(date +%s%3N) - start)) ms"
    tail -n 30 "$log" | cut -c1-300
    bad=1
  fi
  kill -INT $pid 2>/dev/null
  wait $pid
  cp "$ANDROID_AVD_HOME/seam.avd/simee/console.log" "out/$name.console" 2>/dev/null
  grep -a "renderer asked\|unsupported\|panicked\|Counters\|software mode\|guest CPU" "$log" | cut -c1-500 | head -8
  grep -a 'seam end\|seam 30 s' "$log"
  grep -aE 'Kernel panic|BUG:|Oops|rcu.*stall' "out/$name.console" | head -5
  echo "crashes in logcat: $(grep -acE 'F DEBUG  *: \*\*\*|FATAL EXCEPTION' "out/$name.logcat")"
  if [ "$secs" != 0 ]; then
    echo "== $name: profile of the first $secs s"
    perf report -i "out/$name.data" --sort comm,dso --percent-limit 0.3 --stdio 2>/dev/null | grep -v '^#' | grep . | head -12
    perf report -i "out/$name.data" --comm vcpu0 --dso emu --sort sym --percent-limit 0.15 --stdio 2>/dev/null | grep -v '^#' | grep . | sed 's/  *$//' | cut -c1-150 | head -110
    rm -f "out/$name.data"
  fi
}
none=EMU_QEMU=/nonexistent/qemu-system-x86_64
soft=(EMU_X86_BOARD=native EMU_X86_CPU=soft $none)
boot first 0 "${soft[@]}"
[ $bad = 0 ] || exit 1
boot kvm 0 EMU_X86_BOARD=native $none
boot qemu 0 EMU_X86_BOARD=qemu -- -accel off
boot base 40 "${soft[@]}"
boot cache 40 "${soft[@]}" SEAM_CODE_MB=1024
boot mapped 0 "${soft[@]}" SEAM_MAPPED=1
boot base2 0 "${soft[@]}"
boot qemu2 0 EMU_X86_BOARD=qemu -- -accel off
exit $bad
