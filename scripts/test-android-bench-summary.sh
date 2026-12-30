#!/usr/bin/env bash
# Tests for android-bench-summary.sh on synthetic android-bench result lines (no device).
#
#   scripts/test-android-bench-summary.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
sum="$here/android-bench-summary.sh"
work=$(mktemp -d "${TMPDIR:-/tmp}/test-bench-summary.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { if [ "$2" = ok ]; then echo "ok   $1"; else
  echo "FAIL $1"
  fails=$((fails + 1))
fi; }
has() { grep -qF -- "$1" <<<"$2" && echo ok || echo no; }
status() {
  "$@" >/dev/null 2>&1
  [ $? = 2 ] && echo ok || echo no
}
result() { # label vcpu0_runs [kind] [boot] [group]
  echo "label=$1 kind=${3:-emu} avd=x boot=${4:-warm} group=${5:-g} state=booted boot_s=9.1 cpu_s=30.0 vcpu0_runs=$2 load1_start=0.4 load1_boot=0.5 load_starved=no stop_s=0.2"
}
{
  result a 100000
  result b 104000
  result c 96000
  result d 20000
} >"$work/four.result"
out=$("$sum" "$work/four.result")
check "a run far below the others' median is starved" "$(has 'd vcpu0_runs=20000 median_others=100000 ratio=0.20 verdict=starved' "$out")"
check "a run near the median is ok" "$(has 'a vcpu0_runs=100000 median_others=96000 ratio=1.04 verdict=ok' "$out")"
check "the count line" "$(has 'runs=4 with_vcpu0=4 starved=1 fraction=0.5' "$out")"
check "the others' median ignores the run itself" "$(has 'b vcpu0_runs=104000 median_others=96000 ratio=1.08 verdict=ok' "$out")"

{
  result a 100
  result b 100
  result c 50
  result d 49
} >"$work/edge.result"
out=$("$sum" "$work/edge.result")
check "exactly the fraction is ok" "$(has 'c vcpu0_runs=50 median_others=100 ratio=0.50 verdict=ok' "$out")"
check "just under the fraction is starved" "$(has 'd vcpu0_runs=49 median_others=100 ratio=0.49 verdict=starved' "$out")"

{
  result a 100
  result b 100
  result c 80
} >"$work/mid.result"
check "80% is ok at the default" "$(has 'starved=0' "$("$sum" "$work/mid.result")")"
check "80% is starved at VCPU0_FRACTION=0.9" "$(has 'c vcpu0_runs=80 median_others=100 ratio=0.80 verdict=starved' "$(VCPU0_FRACTION=0.9 "$sum" "$work/mid.result")")"

{
  result a 100
  result b 100
  result s "" stock
  result c 10
} >"$work/mixed.result"
out=$("$sum" "$work/mixed.result")
check "a run with no vcpu0_runs is n/a" "$(has 's vcpu0_runs= median_others= ratio= verdict=n/a' "$out")"
check "n/a runs stay out of the medians" "$(has 'runs=4 with_vcpu0=3 starved=1' "$out")"

result a 5 >"$work/one.result"
check "a lone run is n/a" "$(has 'a vcpu0_runs=5 median_others= ratio= verdict=n/a' "$("$sum" "$work/one.result")")"

# A mixed set: first boots (339k) and warm boots (60k) of one group, two images, stock: none of the
# warm boots is flagged, and a starved warm boot still is.
{
  result f1 339000 emu first
  result f2 335000 emu first
  result w1 60000 emu warm
  result w2 62000 emu warm
  result w3 59000 emu warm
  result o1 8000 emu warm other-image
  result o2 8200 emu warm other-image
  result s1 "" stock warm
} >"$work/mixed-set.result"
out=$("$sum" "$work/mixed-set.result")
check "mixed set: no warm boot is flagged against first boots" "$(has 'starved=0' "$out")"
check "mixed set: a warm boot is compared with warm boots" "$(has 'w1 vcpu0_runs=60000 median_others=60500 ratio=0.99 verdict=ok' "$out")"
check "mixed set: another group is its own reference" "$(has 'o1 vcpu0_runs=8000 median_others=8200 ratio=0.98 verdict=ok' "$out")"
result w4 9000 emu warm >>"$work/mixed-set.result"
out=$("$sum" "$work/mixed-set.result")
check "mixed set: a starved warm boot is still flagged" "$(has 'w4 vcpu0_runs=9000 median_others=60000 ratio=0.15 verdict=starved' "$out")"
check "mixed set: one starved run counted" "$(has 'starved=1' "$out")"
# A group of one, and a result with no boot type, have nothing to compare with.
{
  result p 100 emu first
  result q 10 emu warm
} >"$work/lone.result"
check "alone in its boot type is n/a" "$(has 'q vcpu0_runs=10 median_others= ratio= verdict=n/a' "$("$sum" "$work/lone.result")")"
{
  echo "label=old kind=emu vcpu0_runs=10"
  echo "label=old2 kind=emu vcpu0_runs=100"
} >"$work/old.result"
check "a result with no boot type is n/a" "$(has 'old vcpu0_runs=10 median_others= ratio= verdict=n/a' "$("$sum" "$work/old.result")")"

check "a missing file is status 2" "$(status "$sum" "$work/missing.result")"
check "a fraction above 1 is status 2" "$(VCPU0_FRACTION=2 status "$sum" "$work/one.result")"
check "a non-number fraction is status 2" "$(VCPU0_FRACTION=abc status "$sum" "$work/one.result")"

# android-bench.sh records the verdict on its own line: a fake SDK (an adb that says the device is up
# and booted, an emulator that prints its vCPU0 exit counts and waits) stands in for the guest.
if command -v perl >/dev/null 2>&1; then
  mkdir -p "$work/sdk/platform-tools" "$work/sdk/emulator" "$work/repo/scripts/bench"
  cp "$here/android-bench.sh" "$here/android-bench-summary.sh" "$work/repo/scripts/"
  cp "$here/bench/renderer-log.sh" "$work/repo/scripts/bench/"
  cat >"$work/sdk/platform-tools/adb" <<'ADB'
#!/bin/sh
# Up only once the emulator has printed its line (WORK/up): on a loaded host adb could answer first.
[ -e WORK/up ] || exit 1
case "$*" in *get-state*) echo device ;; *sys.boot_completed*) echo 1 ;; esac
# With WORK/slow, calls are counted and the first four `echo`s take a second.
[ -e WORK/slow ] || exit 0
case "$*" in
  *"shell echo hi") echo echo >>WORK/calls; [ "$(grep -c echo WORK/calls)" -gt 4 ] || sleep 1 ;;
  *100000*) echo loop >>WORK/calls ;;
  *md5sum*) echo md5 >>WORK/calls ;;
esac
ADB
  cat >"$work/sdk/emulator/emulator" <<'EMU'
#!/bin/sh
echo "emu: at boot completed: vcpu0: run=$(cat WORK/runs)"
cat WORK/says 2>/dev/null
touch WORK/up
exec sleep 30
EMU
  sed -i.bak "s|WORK|$work|g" "$work/sdk/emulator/emulator" "$work/sdk/platform-tools/adb"
  chmod +x "$work/sdk/platform-tools/adb" "$work/sdk/emulator/emulator"
  bench() { # label runs boot  -> the result line
    echo "$2" >"$work/runs"
    rm -f "$work/up"
    ANDROID_HOME="$work/sdk" STOP_WAIT=0 BENCH_BOOT=$3 BENCH_GROUP=g PORT=5999 \
      "$work/repo/scripts/android-bench.sh" "$1" avd1 stock | tail -1
  }
  bench a 100000 warm >/dev/null
  bench b 104000 warm >/dev/null
  bench f 339000 first >/dev/null
  line=$(bench c 20000 warm)
  check "android-bench.sh marks a starved run" "$(has 'starved=yes vcpu0_starved=yes load_starved=' "$line")"
  check "android-bench.sh records avd, boot and group" "$(has 'avd=avd1 boot=warm group=g' "$line")"
  line=$(bench d 98000 warm)
  check "android-bench.sh leaves a healthy run alone" "$(has 'vcpu0_starved=no load_starved=' "$line")"
  line=$(bench e 330000 first)
  check "android-bench.sh: a first boot is judged against first boots" "$(has 'vcpu0_starved=no' "$line")"
  touch "$work/slow"
  line=$(bench h 98000 warm)
  rm -f "$work/slow"
  check "android-bench.sh runs echo 9 times and each CPU microbenchmark 5 times" \
    "$([ "$(sort "$work/calls" | uniq -c | awk '{ printf "%s=%s ", $2, $1 }')" = "echo=9 loop=5 md5=5 " ] && echo ok || echo no)"
  ms='[0-9]+\.[0-9]{3}'
  check "android-bench.sh writes shell times to the millisecond" \
    "$([[ $line =~ \ echo=$ms\ .*\ loop100k=$ms\ md5x4=$ms\  ]] && echo ok || echo no)"
  check "android-bench.sh: four slow echoes of nine don't move the median" \
    "$(printf '%s\n' "$line" | sed -n 's/.* echo=\([0-9.]*\) .*/\1/p' | awk '{ print ($1 < 1) ? "ok" : "no"; n = 1 } END { if (!n) print "no" }')"
  # A ps whose process grows from 100 to 900 MB at the moment the device is found booted.
  mkdir -p "$work/bin"
  cat >"$work/bin/ps" <<'PS'
#!/bin/sh
case "$*" in *time=*) echo 0:01; exit 0 ;; esac
if [ -e WORK/booted ]; then echo 921600; else echo 102400; fi
PS
  sed -i.bak "s|WORK|$work|g" "$work/bin/ps"
  chmod +x "$work/bin/ps"
  sed -i.bak "s|\*sys.boot_completed\*) echo 1 ;;|*sys.boot_completed*) echo 1; touch $work/booted ;;|" "$work/sdk/platform-tools/adb"
  line=$(PATH="$work/bin:$PATH" bench i 98000 warm)
  check "android-bench.sh reads the memory once more when the boot has ended" "$(has ' peak_rss_mb=900 ' "$line")"
  echo "emu: running Google's gfxstream renderer from /g (r1), because simee's own didn't load: x" >"$work/says"
  line=$(bench g 98000 warm 2>/dev/null)
  check "android-bench.sh: Google's renderer in place of simee's is no result" "$(has ' state=wrong-renderer ' "$line")"
else
  echo "skip android-bench.sh wiring: perl not installed"
fi

[ "$fails" = 0 ] || {
  echo "$fails failed"
  exit 1
}
echo "all passed"
