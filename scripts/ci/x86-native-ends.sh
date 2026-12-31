#!/usr/bin/env bash
# Every way an Android guest ends on simee's own x86 board on KVM (`EMU_X86_BOARD=native`, #4805).
#
#   scripts/ci/x86-native-ends.sh <emu> <adb> <avd> <output dir> [reboots]
#
# 1. `adb reboot`, [reboots] times (20) in a row in one emu process: Android completes each boot on
#    the same port, and emu's memory, threads and open files settle.
# 2. A guest kernel panic: reported on the console, then a reboot that completes.
# 3. `reboot -p`: the guest powers off, and emu exits 0.
# 4. `adb emu kill`: emu exits 0. (`kill -INT` is x86-native-graphics.sh's.)
# 5. `-quit-after-boot`: emu exits 0 by itself once the guest has booted.
set -euo pipefail
emu=${1:?emu} adb_bin=${2:?adb} avd=${3:?avd} out=${4:?output dir} reboots=${5:-20}
mkdir -p "$out"
export EMU_X86_BOARD=native
port=5554
adb() { timeout 20 "$adb_bin" -s "emulator-$port" "$@"; }
fail() {
  echo "::error::$1"
  exit 1
}

pid=
trap '[ -z "$pid" ] || kill -KILL "$pid" 2>/dev/null || true' EXIT

# completed <log> <count>: waits for the log's <count>th "boot completed".
completed() {
  for _ in $(seq 1 900); do
    kill -0 "$pid" 2>/dev/null || fail "emu exited before boot $2 completed"
    [ "$(grep -c '^emu: boot completed in' "$1")" -lt "$2" ] || return 0
    sleep 0.2
  done
  fail "boot $2 didn't complete in 180 s"
}

boot() {
  "$emu" -avd "$avd" -port "$port" -no-audio -verbose >"$1" 2>&1 &
  pid=$!
  completed "$1" 1
}

# ended <what> <exit code> [seconds]: waits (60 s) for emu to exit on its own.
ended() {
  local limit=${3:-60}
  for _ in $(seq 1 $((limit * 5))); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.2
  done
  if kill -0 "$pid" 2>/dev/null; then fail "$1: emu still runs after $limit s"; fi
  local rc=0
  wait "$pid" || rc=$?
  pid=
  [ "$rc" = "$2" ] || fail "$1: emu exited $rc, not $2"
  echo "$1: exit $rc"
}

# held <boot>: what emu holds, once the boot has settled a little: the guest's RAM (the mappings of
# 512 MiB and more), which fills as the guest touches it, and everything else, which a leak grows.
held() {
  sleep 2
  local ram rest threads files
  cat "/proc/$pid/smaps" >"$out/smaps.txt"
  read -r ram rest < <(awk '/^Size:/ {big = $2 >= 524288} /^Rss:/ {if (big) ram += $2; else rest += $2}
    END {print int(ram / 1024), int(rest / 1024)}' "$out/smaps.txt")
  if [ $(($1 % 10)) = 1 ]; then cp "$out/smaps.txt" "$out/smaps-$1.txt"; fi
  threads=$(find "/proc/$pid/task" -mindepth 1 -maxdepth 1 | wc -l)
  files=$(find "/proc/$pid/fd" -mindepth 1 | wc -l)
  echo "$1 $ram $rest $threads $files" | tee -a "$out/held.txt"
}

"$adb_bin" start-server
: >"$out/held.txt"
echo "::group::$reboots reboots (boot, guest RAM MiB, other memory MiB, threads, files)"
log=$out/reboots.log
boot "$log"
held 0
for n in $(seq 1 "$reboots"); do
  adb reboot
  completed "$log" $((n + 1))
  held "$n"
done
# Each boot gives back what its threads freed (#6433). Kept, it is up to 60 MiB of "other memory" from
# whichever boot first keeps it, which the line below then takes for growth.
back=$(grep -c '^emu: boot: [0-9]* MiB of freed memory given back' "$log" || true)
[ "$back" -ge $((reboots + 1)) ] || fail "emu gave freed memory back after $back of $((reboots + 1)) boots"
# The renderer and allocator warm up over the first five boots, which don't count. For threads and
# files, compare the median of boots 5 to 9 with the last five's. What the renderer has open depends
# on what is drawn as the count is taken, and swings by 25 files from boot to boot; a leak of two a
# reboot is 22 between the medians. Memory swings by 60 MiB from boot to boot, so those medians once
# stood 42 apart with no leak: fit a line through every boot instead, and allow it the slope that is
# 40 MiB between the same two places (3.6 MiB a reboot over 20; eight runs without a leak: -2 to 2).
python3 -I - "$out/held.txt" <<'PY'
import statistics, sys
rows = [list(map(int, l.split())) for l in open(sys.argv[1])]
early, late = rows[5:10], rows[-5:]
bad = []
memory = [r[2] for r in rows[5:]]
slope = statistics.linear_regression(range(len(memory)), memory).slope
allowed = 40 / (len(rows) - 10)
print(f"other memory: {slope:.2f} MiB a reboot, {allowed:.2f} allowed")
if slope > allowed:
    bad.append("other memory")
for i, (name, slack) in enumerate([("threads", 4), ("files", 12)], 3):
    a, b = (statistics.median(r[i] for r in part) for part in (early, late))
    print(f"{name}: {a:g} early, {b:g} late")
    if b > a + slack:
        bad.append(name)
if bad:
    sys.exit(f"::error::grew over the reboots: {', '.join(bad)}")
PY
echo "::endgroup::"

echo "::group::A kernel panic"
adb root >/dev/null || true
for _ in $(seq 1 50); do
  [ "$(adb shell id -u 2>/dev/null | tr -d '\r')" != 0 ] || break
  sleep 0.2
done
adb shell 'echo c >/proc/sysrq-trigger' >/dev/null 2>&1 || true
completed "$log" $((reboots + 2))
console="${ANDROID_AVD_HOME:?}/$avd.avd/simee/console.log"
grep -aq 'Kernel panic - not syncing: sysrq' "$console" || fail "the panic isn't on the console"
echo "::endgroup::"

echo "::group::Power-off, emu kill and quit after boot"
adb shell reboot -p >/dev/null 2>&1 || true
ended "a guest power-off" 0
grep -q 'stopped after.*PowerOff' "$log" || fail "emu doesn't say the guest powered off"
boot "$out/kill.log"
adb emu kill
ended "emu kill" 0
"$emu" -avd "$avd" -port "$port" -no-audio -verbose -quit-after-boot 180 >"$out/quit.log" 2>&1 &
pid=$!
ended "-quit-after-boot" 0 180
grep -q '^emu: -quit-after-boot: boot completed, quitting' "$out/quit.log" || fail "emu doesn't say it quit after the boot"
echo "::endgroup::"
