#!/usr/bin/env bash
# Simee's own x86 board on KVM (`EMU_X86_BOARD=native`) for a long time (#4823):
#
#   scripts/ci/x86-native-soak.sh <emu> <adb> <avd> <output dir> boots <count>
#   scripts/ci/x86-native-soak.sh <emu> <adb> <avd> <output dir> use <minutes>
#
# boots: starts emu on the same userdata <count> times, each to `sys.boot_completed` and a clean stop.
# use: one device, its screen, apps, disk and network driven round after round; what emu holds (memory
# beside the guest's RAM, threads, files) is noted each minute and must not grow, nor may the
# guest's RAM with the graphics memory the guest maps.
# Fails on a boot that doesn't complete, a device that stops answering, a kernel fault or an app that
# crashed in native code; in use, in the round it crashed. The guest kernel's log is in emu.log.
set -euo pipefail
emu=${1:?emu} adb_bin=${2:?adb} avd=${3:?avd} out=${4:?output dir} what=${5:?boots or use} much=${6:?how many}
mkdir -p "$out"
# A path that can't run: the native board must not look for QEMU.
export EMU_X86_BOARD=native EMU_QEMU=/nonexistent/qemu-system-x86_64
port=5554 pid=
adb() { timeout 60 "$adb_bin" -s "emulator-$port" "$@"; }
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT
fail() {
  echo "::error::$1"
  echo "$1" >>"$out/report.txt"
  exit 1
}
faults='Kernel panic|BUG:|Oops|soft lockup|rcu.*stall|hung_task'

boot() { # boot <log>: prints the ms it took.
  local start
  start=$(date +%s%3N)
  "$emu" -avd "$avd" -port "$port" -profile full -no-audio -verbose -show-kernel -logcat-output "$out/logcat" >"$1" 2>&1 &
  pid=$!
  # emu's line can follow the guest kernel's text on one line, so it isn't looked for at the start.
  until grep -aq 'emu: boot completed in' "$1"; do
    kill -0 "$pid" 2>/dev/null || fail "emu exited before the boot completed: $(tail -1 "$1")"
    [ $(($(date +%s%3N) - start)) -lt 180000 ] || fail "no boot in 180 s"
    sleep 0.1
  done
  took=$(($(date +%s%3N) - start))
}

stop() { # stop <log>
  local rc=0
  kill -INT "$pid"
  for _ in $(seq 300); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  if kill -0 "$pid" 2>/dev/null; then fail "emu still runs 30 s after SIGINT"; fi
  wait "$pid" || rc=$?
  pid=
  # 130: ended by SIGINT.
  [ "$rc" = 0 ] || [ "$rc" = 130 ] || fail "emu exited $rc"
  ! grep -aE "$faults" "$1" || fail "the guest's kernel complained"
}

crashes() { grep -a 'F DEBUG *:.*>>>' "$out/logcat" 2>/dev/null | sed 's/.*>>> \(.*\) <<<.*/\1/' | sort | uniq -c || true; }

# The guest's crash log holds nothing but crashes, so it keeps them however fast the rest of the
# logcat rolls over. An app that crashes once is likely to go on: the first round is the one to know.
crashed() { # crashed <round>
  local names why
  crash_log "$1"
  grep -q ' F DEBUG .*>>>' "$out/crash.txt" || return 0
  sleep 2 # The rest of the dump, if this caught it half written.
  crash_log "$1"
  names=$(sed -n 's/.* F DEBUG *:.*>>> \(.*\) <<<.*/\1/p' "$out/crash.txt" | sort | uniq -c | awk '{ n = $1; $1 = ""; printf "%s%s (%d)", sep, substr($0, 2), n; sep = ", " }')
  why=$(sed -n 's/.* F DEBUG *: Abort message: //p' "$out/crash.txt" | head -1)
  fail "native crashes by round $1: $names; abort message: ${why:-none}"
}
crash_log() { # crash_log <round>
  adb logcat -b crash -d >"$out/crash.txt" 2>"$out/crash.err" || fail "no crash log in round $1: $(tail -1 "$out/crash.err")"
}

"$adb_bin" start-server
if [ "$what" = boots ]; then
  for n in $(seq "$much"); do
    boot "$out/emu.log"
    echo "$n $took" >>"$out/boots.txt"
    stop "$out/emu.log"
    crashes >>"$out/crashes.txt"
  done
  sort -n -k2 "$out/boots.txt" | awk '{ v[NR] = $2 } END { printf "%d boots, ms: least %d, median %d, 95th %d, most %d\n", NR, v[1], v[int((NR + 1) / 2)], v[int((NR * 95 + 99) / 100)], v[NR] }' | tee "$out/report.txt"
  [ ! -s "$out/crashes.txt" ] || fail "native crashes: $(sort "$out/crashes.txt" | uniq -c | tr '\n' ';')"
  exit 0
fi

boot "$out/emu.log"
log=$out/emu.log
crashed 0
adb shell 'settings put global stay_on_while_plugged_in 7; input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard' || true
end=$(($(date +%s) + much * 60)) noted=0 round=0
: >"$out/held.txt"
while [ "$(date +%s)" -lt "$end" ]; do
  round=$((round + 1))
  adb shell 'am start -W -a android.settings.SETTINGS >/dev/null
    for i in 1 2 3; do input swipe 500 1500 500 400 120; input swipe 500 400 500 1500 120; done
    input keyevent KEYCODE_HOME
    dd if=/dev/zero of=/data/local/tmp/soak bs=1048576 count=64 conv=fsync 2>/dev/null
    dd if=/data/local/tmp/soak of=/dev/null bs=1048576 2>/dev/null
    rm /data/local/tmp/soak
    am force-stop com.android.settings' >"$out/round.txt" 2>&1 || fail "the device stopped answering in round $round: $(tail -1 "$out/round.txt")"
  head -c 8388608 /dev/urandom >"$out/blob"
  adb push "$out/blob" /data/local/tmp/blob >/dev/null || fail "adb push failed in round $round"
  adb pull /data/local/tmp/blob "$out/back" >/dev/null || fail "adb pull failed in round $round"
  cmp "$out/blob" "$out/back" || fail "the file came back different in round $round"
  kill -0 "$pid" 2>/dev/null || fail "emu exited in round $round"
  crashed "$round"
  if [ $(($(date +%s) - noted)) -ge 60 ]; then
    noted=$(date +%s)
    # The mappings of 512 MiB and more are the guest's RAM, which it has touched all of by now, and the
    # 16 GiB area it takes graphics buffers from (one mapping: GuestRam::discard keeps it whole); the
    # rest is emu's own.
    cat "/proc/$pid/smaps" >"$out/smaps.txt"
    awk -v round="$round" -v threads="$(find "/proc/$pid/task" -mindepth 1 -maxdepth 1 | wc -l)" -v files="$(find "/proc/$pid/fd" -mindepth 1 | wc -l)" \
      '/^Size:/ { big = $2 >= 524288 } /^Rss:/ { if (big) ram += $2; else rest += $2 }
      END { print round, int(ram / 1024), int(rest / 1024), threads, files }' "$out/smaps.txt" >>"$out/held.txt"
    # In the job's log too: a runner that dies takes the files with it.
    [ $(($(wc -l <"$out/held.txt") % 5)) -ne 1 ] ||
      echo "round, guest RAM MiB, other MiB, threads, files: $(tail -1 "$out/held.txt"); the host has $(awk '/^MemAvailable/ { print int($2 / 1024) }' /proc/meminfo) MiB and $(df -m --output=avail "$out" | tail -1 | tr -d ' ') MiB of disk left"
  fi
done
# One that crashed as the last round ended is written a moment later.
sleep 5
crashed "$round"
# The first tenth warms the renderer and the allocator up; the median of the next tenth is compared
# with the last tenth's.
python3 -I - "$out/held.txt" <<'PY' | tee "$out/report.txt"
import statistics, sys
rows = [list(map(int, l.split())) for l in open(sys.argv[1])]
n = max(len(rows) // 10, 1)
early, late = rows[n : 2 * n] or rows[:1], rows[-n:]
print(f"{rows[-1][0]} rounds, {len(rows)} notes")
bad = []
for i, (name, slack) in enumerate([("guest RAM and graphics memory MiB", 16), ("other memory MiB", 64), ("threads", 8), ("files", 25)], 1):
    a, b = (statistics.median(r[i] for r in part) for part in (early, late))
    print(f"{name}: {a:g} early, {b:g} late, {max(r[i] for r in rows)} at most")
    if b > a + slack:
        bad.append(name)
print(f"::error::grew in use: {', '.join(bad)}" if bad else "nothing grew")
PY
! grep -q '^::error::' "$out/report.txt" || fail "emu grew in use"
stop "$log"
