#!/usr/bin/env bash
# How long `simee shutdown` takes with and without the guest writing its files out first, and what each
# keeps (#5618):
#
#   scripts/ci/shutdown-time.sh <simee> <output dir> <rounds>
#
# Linux with KVM. Four guests: idle, one that writes all the time, one whose adb daemon hangs (it takes
# connections and answers nothing) and one whose adb daemon is gone. Each round boots the device, writes a
# file, and shuts it down at once. With the sync the file must be there on the next boot. The guests that
# can't be asked must be down soon after the sync's 5 s, and the shutdown must say that it didn't sync.
set -euo pipefail
simee=$(realpath "${1:?simee}") out=${2:?output dir} rounds=${3:?rounds}
mkdir -p "$out"
out=$(realpath "$out")
adb_bin=${ANDROID_HOME:?}/platform-tools/adb
work=$(mktemp -d "${RUNNER_TEMP:-/tmp}/stop.XXXXXX")
export SIMEE_STATE_DIR=$work/state ANDROID_AVD_HOME=$work/avd
mkdir "$ANDROID_AVD_HOME"
table=$out/table.md rows=$out/rows.tsv failed=0 serial=""
: >"$rows"

now() { date +%s%3N; }
pid_of() { pgrep -o -f -- "/emu -avd stop " || true; }
sh() { timeout "${2:-30}" "$adb_bin" -s "$serial" shell "$1" </dev/null | tr -d '\r'; }
# shellcheck disable=SC2329 # the trap calls it
cleanup() {
  local p
  p=$(pid_of)
  [ -z "$p" ] || kill -INT "$p" 2>/dev/null || true
}
trap cleanup EXIT

boot() {
  "$simee" boot stop --timeout 300 >"$out/boot.log" 2>&1 </dev/null || {
    cat "$out/boot.log"
    exit 1
  }
  serial=$(sed -n 's/^emu: stop on \(emulator-[0-9]*\) .*/\1/p' "$ANDROID_AVD_HOME/stop.avd/simee/emu.log" | tail -1)
}
# Runs a line as the guest's root that ends the connection it comes over.
as_root() {
  # Refused now and then right after a boot.
  local try
  for try in 1 2 3 4 5; do
    ! timeout 10 "$adb_bin" -s "$serial" root >/dev/null 2>&1 || break
    sleep "$try"
  done
  sleep 2
  timeout 10 "$adb_bin" -s "$serial" wait-for-device
  timeout 5 "$adb_bin" -s "$serial" shell "$1" </dev/null >/dev/null 2>&1 || true
  if timeout 3 "$adb_bin" -s "$serial" shell true </dev/null >/dev/null 2>&1; then
    echo "::error::adb still answers after '$1'"
    exit 1
  fi
}
# down <guest> <sync|no-sync>: one timed shutdown; its line goes to the rows.
down() {
  local guest=$1 how=$2 flags=() start
  [ "$how" = sync ] || flags=(--no-sync)
  start=$(now)
  timeout 120 "$simee" shutdown stop "${flags[@]}" 2>"$out/down.err" || {
    cat "$out/down.err"
    echo "::error::$guest, $how: it didn't shut down"
    exit 1
  }
  ms=$(($(now) - start))
  [ ! -s "$out/down.err" ] || sed "s/^/$guest, $how: /" "$out/down.err"
  while [ -n "$(pid_of)" ]; do sleep 0.1; done
  printf '%s\t%s\t%s\t' "$guest" "$how" "$ms" >>"$rows"
}

"$simee" create stop --platform android --system-image 36 --ram-mb 2048
boot
sleep 20
"$simee" shutdown stop
for ((r = 1; r <= rounds; r++)); do
  # The order turns each round, so neither way always comes after the other.
  ways=(sync no-sync)
  [ $((r % 2)) = 1 ] || ways=(no-sync sync)
  for guest in idle writing hung gone; do
    for how in "${ways[@]}"; do
      boot
      writer=""
      if [ "$guest" = writing ]; then
        # shellcheck disable=SC2016 # the guest's shell expands it
        timeout 300 "$adb_bin" -s "$serial" shell 'i=0; while true; do i=$(((i+1)%8)); dd if=/dev/zero of=/data/local/tmp/load$i bs=1048576 count=64 2>/dev/null; done' >/dev/null 2>&1 </dev/null &
        writer=$!
      fi
      sleep 5
      sh "echo $guest-$how-$r >/data/local/tmp/last"
      # shellcheck disable=SC2016 # the guest's shell expands it
      case $guest in
        hung) as_root 'kill -STOP $(pidof adbd)' ;;
        gone) as_root 'stop adbd' ;;
        *) ;;
      esac
      down "$guest" "$how"
      [ -z "$writer" ] || wait "$writer" || true
      boot
      kept=no
      [ "$(sh 'cat /data/local/tmp/last')" != "$guest-$how-$r" ] || kept=yes
      echo "$kept" >>"$rows"
      tail -1 "$rows"
      sh 'rm -f /data/local/tmp/load*; sync'
      "$simee" shutdown stop
      while [ -n "$(pid_of)" ]; do sleep 0.1; done
      [ "$how" = sync ] || continue
      case $guest in
        idle | writing)
          if [ "$kept" = no ]; then
            echo "::error::$guest: a file written before the shutdown is gone"
            failed=1
          fi
          ;;
        *)
          if [ ! -s "$out/down.err" ] || [ "$ms" -gt 8000 ]; then
            echo "::error::$guest: down after $ms ms, and it said: $(cat "$out/down.err")"
            failed=1
          fi
          ;;
      esac
    done
  done
done
python3 -I - "$rows" <<'PY' | tee "$table"
import statistics, sys
rows = [l.rstrip("\n").split("\t") for l in open(sys.argv[1])]
print("| Guest | Shutdown | Median | Lowest to highest | File written just before kept |\n|---|---|---|---|---|")
for guest in ("idle", "writing", "hung", "gone"):
    for how in ("no-sync", "sync"):
        ms = sorted(int(r[2]) for r in rows if r[:2] == [guest, how])
        kept = sum(r[3] == "yes" for r in rows if r[:2] == [guest, how])
        print(f"| {guest} | {how} | {statistics.median(ms) / 1000:.2f} s | {ms[0] / 1000:.2f} to {ms[-1] / 1000:.2f} s | {kept} of {len(ms)} |")
PY
exit "$failed"
