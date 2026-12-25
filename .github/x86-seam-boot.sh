#!/usr/bin/env bash
# Two boots of the AVD `seam` on simee's own x86-64 CPU with one vCPU, timed, the first one profiled.
set -uo pipefail
mkdir -p out
export EMU_X86_BOARD=native EMU_X86_CPU=${EMU_X86_CPU:-soft} EMU_QEMU=/nonexistent/qemu-system-x86_64
adb_bin=$ANDROID_HOME/platform-tools/adb
adb() { timeout 60 "$adb_bin" -s emulator-5554 "$@"; }
"$adb_bin" start-server
ok=0
for n in 1 2; do
  log=out/boot$n.log
  start=$(date +%s%3N)
  target/dist/emu -avd seam -port 5554 -cores 1 -no-audio -verbose -show-kernel -logcat-output "out/boot$n.logcat" >"$log" 2>&1 &
  pid=$!
  [ $n != 2 ] || perf record -q -F 499 -e cpu-clock -p $pid -o out/perf.data -- sleep 100 >/dev/null 2>&1 &
  zygote=
  for _ in $(seq 1 2400); do
    kill -0 $pid 2>/dev/null || break
    [ -n "$zygote" ] || ! grep -aq "boot_progress_start\|AndroidRuntime START com.android.internal.os.ZygoteInit" "out/boot$n.logcat" 2>/dev/null || {
      zygote=$(($(date +%s%3N) - start))
      echo "boot $n: zygote after $zygote ms"
    }
    ! grep -q '^emu: boot completed in' "$log" || break
    sleep 0.2
  done
  if grep '^emu: boot completed in' "$log"; then
    echo "boot $n: completed after $(($(date +%s%3N) - start)) ms"
    ok=$((ok + 1))
    adb shell 'logcat -b events -d | grep boot_progress; getprop | grep boottime; uptime'
  else
    echo "boot $n: not completed after $(($(date +%s%3N) - start)) ms"
  fi
  echo "== threads"
  top -H -b -n 1 -p $pid 2>/dev/null | head -20
  kill -INT $pid 2>/dev/null
  wait $pid
  echo "boot $n: exit $?"
  cp "$ANDROID_AVD_HOME/seam.avd/simee/console.log" "out/console$n.log"
  scripts/x86-boot-stage.sh "out/console$n.log"
  grep -a "simee's own\|vcpu0\|stopped after\|vCPUs started" "$log" | tail -8
  grep -a 'renderer asked\|unsupported\|panicked' "$log" | head -5
  grep -a 'seam end' "$log"
  grep -aE 'Kernel panic|BUG:|Oops|rcu.*stall' "out/console$n.log" | head
  grep -acE 'F DEBUG|FATAL EXCEPTION' "out/boot$n.logcat"
  [ $ok = $n ] || break
done
wait
echo "== profile of the second boot's first 100 s"
perf report -i out/perf.data --sort comm,dso --percent-limit 0.3 --stdio 2>/dev/null | grep -v '^#' | head -30
perf report -i out/perf.data --comm vcpu0 --sort sym -w 90 --percent-limit 0.3 --stdio 2>/dev/null | grep -v '^#' | cut -c1-130 | head -80
rm -f out/perf.data
[ $ok = 2 ]
