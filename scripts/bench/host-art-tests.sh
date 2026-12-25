#!/usr/bin/env bash
# The same tests on host ART and on a booted emulator (#4483): what a test tier with no device
# costs against one with a device, on one host (Linux x86_64, or a Mac with Apple silicon).
#
#   scripts/bench/host-art-tests.sh [--art DIR] [--api N] [--tag TAG] [--arms "host-art emu"] [--runs N]
#                                   [--port N] [--cores N] [--ram MB] [--cache DIR]
#                                   [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# The tests: scripts/bench/host-art-tests/Suite.java, 18 tests of plain framework code (Uri,
# Parcel and Bundle, JSON, text spans, patterns and layout, SQLite, ArrayMap and sparse arrays,
# Matrix, Path, drawing into a Bitmap, a Looper and Handler), one dex that runs unchanged on both
# arms.
#
#   host-art  R8's host ART 15 with the image's boot jars and layoutlib 15.0.1's libandroid_runtime
#             (scripts/host-art/lib.sh, pinned and sha1-checked, cached under --cache); each run is
#             a fresh `dalvikvm64` process. No boot, so its time to the first result is one run.
#             With --art DIR, the host ART auto-mobile-oss/host-art's build/build.sh made there (its <dir> or
#             <dir>/out) instead, with an API 36 image and layoutlib 16.0.1: the only one that runs
#             on a Mac.
#   emu       this checkout's emu on an AVD of the same image, created once and booted once
#             untimed (its first boot); each round boots it (launch until sys.boot_completed),
#             pushes the dex and runs it with `app_process`, one fresh process per run.
#
# Per arm and round: launch to the first suite result (s); a suite run in a fresh process (s, the
# median of --runs (5) runs); the tests alone inside the process (ms); for emu also the boot (s).
# A run whose suite has a failure records "failed". Default image system-images/android-35/
# default/x86_64 (--api 35): host ART 15 can't run API 36's graphics (docs/research/host-art.md
# section 9); with --art, android-36 and, on a Mac, arm64-v8a. The emu arm needs adb and, on Linux,
# /dev/kvm; on Linux x86_64 it runs as a user's does, on simee's own board (runs before #4826 had it
# in QEMU). Results: bench/results/.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
# shellcheck source=../host-art/lib.sh
. "$BENCH_REPO/scripts/host-art/lib.sh"
art_dir="" api=""
tag=default
arms="host-art emu"
runs=5
port=5730
cores=4
ram=2048
cache=${XDG_CACHE_HOME:-$HOME/.cache}/simee/host-art
while [ $# -gt 0 ]; do
  case $1 in
    --art)
      art_dir=$2
      shift 2
      ;;
    --api)
      api=$2
      shift 2
      ;;
    --tag)
      tag=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --runs)
      runs=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    --cores)
      cores=$2
      shift 2
      ;;
    --ram)
      ram=$2
      shift 2
      ;;
    --cache)
      cache=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ -n "$art_dir" ]; then
  [ -x "$art_dir/bin/dalvikvm" ] || art_dir=$art_dir/out
  [ -x "$art_dir/bin/dalvikvm" ] || bench_die "--art: no host ART of auto-mobile-oss/host-art's build/build.sh in ${art_dir%/out}"
fi
api=${api:-$([ -n "$art_dir" ] && echo 36 || echo 35)}
for v in api runs port cores ram; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a number" ;; *) ;; esac
done
[ "$BENCH_QUICK" = 1 ] && runs=2
abi=x86_64
case $(uname -s)-$(uname -m) in
  Linux-x86_64) ;;
  Darwin-arm64)
    [ -n "$art_dir" ] || bench_skip "host ART's prebuilt runs on Linux x86_64 only: --art DIR takes one auto-mobile-oss/host-art's build/build.sh made"
    abi=arm64-v8a
    ;;
  *) bench_skip "host ART runs on Linux x86_64 and on a Mac with Apple silicon" ;;
esac
read -r -a arm_list <<<"$arms"
for a in "${arm_list[@]}"; do
  case $a in host-art | emu) ;; *) bench_die "--arms: expected host-art and/or emu, got $a" ;; esac
done
want_emu=0
case " $arms " in *" emu "*) want_emu=1 ;; *) ;; esac

if [ "$want_emu" = 1 ]; then
  [ "$(uname -s)" = Darwin ] || [ -w /dev/kvm ] || bench_skip "no writable /dev/kvm for the emu arm (--arms host-art runs without it)"
  android_env
  android_port "$port"
else
  BENCH_SDK=${ANDROID_HOME:-$([ "$(uname -s)" = Darwin ] && echo "$HOME/Library/Android/sdk" || echo "$HOME/Android/Sdk")}
fi
image_dir "system-images/android-$api/$tag/$abi"

bench_start host-art-tests
android_jar=$BENCH_SDK/platforms/android-$api/android.jar
if [ -n "$art_dir" ]; then
  bench_log "fetching the pinned layoutlib into $cache"
  hart_fetch_layoutlib16 "$cache" || bench_die "fetching layoutlib failed"
  HART_ART=$art_dir
  [ -f "$android_jar" ] || bench_die "--art needs the SDK's platforms;android-$api ($android_jar)"
  runtime="simee's host ART, layoutlib 16.0.1"
else
  bench_log "fetching the pinned host ART and layoutlib into $cache"
  hart_fetch "$cache" || bench_die "fetching the host ART pieces failed"
  [ -f "$android_jar" ] || android_jar=$HART_ANDROID_ALL
  runtime="R8's host ART 15, layoutlib 15.0.1"
fi

# The image's boot classpath, kept per image build in the cache.
build=$(sed -n 's/^ro.build.id=//p' "$IMAGE_DIR/build.prop" 2>/dev/null)
fw=$cache/framework-${build:-unknown}-$api-$tag-$abi
[ -s "$fw/bootclasspath.txt" ] || "$BENCH_REPO/scripts/host-art/extract-framework.sh" "$IMAGE_DIR/system.img" "$fw" >&2 ||
  bench_die "extracting the framework from $IMAGE_DIR failed"

# The suite, as dex.
suite=$BENCH_WORK/suite
mkdir -p "$suite/classes"
javac --release 17 -nowarn -cp "$android_jar" -d "$suite/classes" "$BENCH_DIR/host-art-tests/Suite.java" ||
  bench_die "compiling the suite failed"
java -cp "$HART_ART/framework/d8.jar" com.android.tools.r8.D8 --min-api "$api" --lib "$android_jar" \
  --output "$suite/suite.jar" "$suite"/classes/*.class 2>/dev/null || bench_die "dexing the suite failed"

# Host ART's boot classpath, layoutlib's class lists (found once, about 30 s) and the rewritten jars.
hart_setup "$HART_ART" "$fw" "$android_jar" "$cache/run-${build:-unknown}-$api-$tag-$abi" "$HART_NATIVE" >&2 ||
  bench_die "setting up host ART failed"

field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# The suite's summary line, or "" when it didn't run to the end or a test failed.
suite_ok() {
  local line
  line=$(grep '^suite ' <<<"$1" | tail -1)
  [ -n "$line" ] && [ "$(field failed "$line")" = 0 ] && echo "$line"
}

# suite_failed ARM LOG: the run counts as failed, and the arm's first failure shows what it said.
FAILED_ARMS=""
suite_failed() {
  RUN_S=failed RUN_MS=failed
  case $FAILED_ARMS in *"[$1]"*) return ;; *) ;; esac
  FAILED_ARMS+="[$1]"
  bench_log "$1: the suite failed; the end of its output:"
  tail -25 "$2" | cut -c1-300 >&2
}

# One fresh host ART process per run; sets RUN_S (wall, s) and RUN_MS (tests alone).
host_run() {
  local t0 outp
  t0=$(now)
  outp=$(hart_main "$suite/suite.jar" Suite 2>>"$BENCH_WORK/host-art.log")
  RUN_S=$(since "$t0" 3)
  RUN_MS=$(field ms "$(suite_ok "$outp")")
  [ -n "$RUN_MS" ] || {
    echo "$outp" >>"$BENCH_WORK/host-art.log"
    suite_failed "host ART" "$BENCH_WORK/host-art.log"
  }
}
# One fresh app_process on the device per run.
emu_run() {
  local t0 outp
  t0=$(now)
  outp=$(with_timeout "$BENCH_ADB" -s "emulator-$port" shell CLASSPATH=/data/local/tmp/suite.jar app_process /system/bin Suite 2>&1 | tr -d '\r')
  RUN_S=$(since "$t0" 3)
  RUN_MS=$(field ms "$(suite_ok "$outp")")
  [ -n "$RUN_MS" ] || {
    echo "$outp" >>"$BENCH_WORK/emu.log"
    suite_failed emu "$BENCH_WORK/emu.log"
  }
}
# record ARM FIRST_S: the round's samples from RUNS_S and RUNS_MS.
record() {
  bench_sample "$1" "launch to first suite result, s" "$2"
  bench_sample "$1" "suite in a fresh process, s" "$(printf '%s\n' "${RUNS_S[@]}" | grep -v failed | median)"
  bench_sample "$1" "tests alone, ms" "$(printf '%s\n' "${RUNS_MS[@]}" | grep -v failed | median)"
}

round_host() {
  local i first
  RUNS_S=() RUNS_MS=()
  for i in $(seq 1 "$runs"); do
    host_run
    [ "$i" = 1 ] && first=$RUN_S
    RUNS_S+=("$RUN_S") RUNS_MS+=("$RUN_MS")
  done
  record "host ART" "$first"
}

avd=host-art-tests-$$
round_emu() {
  local i t0 first push_s
  RUNS_S=() RUNS_MS=()
  t0=$(now)
  if ! android_boot emu "$avd" "$port" "$BENCH_WORK/emu-$BENCH_ROUND.log"; then
    bench_sample emu "boot until sys.boot_completed, s" failed
    return
  fi
  bench_sample emu "boot until sys.boot_completed, s" "$BOOT_S"
  push_s=$(now)
  with_timeout "$BENCH_ADB" -s "emulator-$port" push "$suite/suite.jar" /data/local/tmp/suite.jar >/dev/null 2>&1 ||
    bench_log "adb push failed"
  bench_sample emu "adb push of the suite, s" "$(since "$push_s" 3)"
  for i in $(seq 1 "$runs"); do
    emu_run
    if [ "$i" = 1 ]; then
      if [ "$RUN_S" = failed ]; then first=failed; else first=$(since "$t0" 2); fi
    fi
    RUNS_S+=("$RUN_S") RUNS_MS+=("$RUN_MS")
  done
  record emu "$first"
  android_stop "$BOOT_PID" "$port"
}

if [ "$want_emu" = 1 ]; then
  emu_ready
  avd_create "$avd" "$IMAGE_DIR" -cores "$cores" -memory "$ram"
  bench_log "priming boot of $avd (its first boot, not measured)"
  android_boot emu "$avd" "$port" "$BENCH_WORK/emu-prime.log" || bench_die "the priming boot failed; see $BENCH_WORK/emu-prime.log"
  android_stop "$BOOT_PID" "$port"
fi

for BENCH_ROUND in $(seq 1 "$([ "$BENCH_QUICK" = 1 ] && echo 1 || echo "$BENCH_ROUNDS")"); do
  order=("${arm_list[@]}")
  # Alternate the arms' order from round to round.
  if [ $((BENCH_ROUND % 2)) = 0 ] && [ "${#order[@]}" = 2 ]; then order=("${order[1]}" "${order[0]}"); fi
  for a in "${order[@]}"; do
    case $a in
      host-art) round_host ;;
      emu) round_emu ;;
      *) ;;
    esac
  done
  bench_checkpoint "host ART,emu"
done
bench_finish "host ART,emu" "Image: $IMAGE_DIR (${build:-unknown}); the same 18-test dex (scripts/bench/host-art-tests/Suite.java) on host ART ($runtime) and on emu ($cores vCPUs, $ram MB, warm boots after an unmeasured first boot, app_process). $runs fresh processes per arm and round."
[ -z "$FAILED_ARMS" ] || bench_die "the suite failed on: $FAILED_ARMS"
