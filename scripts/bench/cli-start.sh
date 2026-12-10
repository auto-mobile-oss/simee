#!/usr/bin/env bash
# The `simee` CLI's cold start per automation step (#3017): a script runs one process per step,
# so process start and argument parsing are part of every step.
#
#   scripts/bench/cli-start.sh [--simee BIN] [--baseline SIMEE] [--runs N]
#                              [--rounds N] [--quick] [--out DIR] [--no-quiet-gate]
#
# Each round, for each build in turn (this checkout's, and --baseline's for a before/after,
# alternating), hyperfine (-N, 5 warm-ups) times --runs (20) runs each of `simee --version`,
# `simee help`, and `simee screenshot <avd> <file>` forwarded to that build's `simee serve` on a
# private socket, and records the medians; `/bin/true` once a round is the floor of starting any
# process. The screenshot's device is an AVD on a fake system image, advertised as running by
# scripts/bench/fake-emu-console.py, which writes a 2x1 PNG at once: what is timed is the CLI
# process and the socket round trip, not a device. Everything lives in a temporary HOME, AVD home
# and SDK, removed on exit. Needs hyperfine. --quick: one round, 5 runs.
# Reproduces docs/benchmarks.md "CLI cold start".
set -uo pipefail
. "$(dirname "$0")/lib.sh"
runs=20
baseline=""
while [ $# -gt 0 ]; do
  case $1 in
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    --baseline)
      baseline=$2
      shift 2
      ;;
    --runs)
      runs=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 1 ] && runs=5
command -v hyperfine >/dev/null || bench_skip "no hyperfine (cargo install hyperfine, or apt-get install hyperfine)"
[ -z "$baseline" ] || [ -x "$baseline" ] || bench_die "no simee at $baseline"
bench_start cli-start
simee_ready
case $(uname -m) in
  arm64 | aarch64) abi=arm64-v8a ;;
  *) abi=x86_64 ;;
esac
sock_dir
root="$SOCK_DIR/r"
image="$root/sdk/system-images/android-36/google_apis/$abi"
mkdir -p "$root/home" "$root/avd" "$image"
printf s >"$image/system.img"
printf 'AndroidVersion.ApiLevel=36\nSystemImage.TagId=google_apis\n' >"$image/source.properties"
export HOME="$root/home" ANDROID_HOME="$root/sdk" ANDROID_AVD_HOME="$root/avd"
unset ANDROID_SDK_ROOT ANDROID_USER_HOME ANDROID_EMULATOR_HOME SIMEE_IN_PROCESS SIMEE_AUTOSTART SIMEE_VERBOSE SIMEE_REQUIRE_SERVER
avd=cli-start
SIMEE_IN_PROCESS=1 "$BENCH_SIMEE" create "$avd" --platform android --system-image "system-images;android-36;google_apis;$abi" >/dev/null ||
  bench_die "creating the AVD failed"
python3 -I "$BENCH_DIR/fake-emu-console.py" "$ANDROID_AVD_HOME" "$HOME/Library/Caches/TemporaryItems/avd/running" "$avd" \
  >"$BENCH_WORK/fake.out" 2>&1 &
fake=$!
bench_track "$fake"
for _ in $(seq 1 50); do
  grep -q ready "$BENCH_WORK/fake.out" && break
  sleep 0.1
done
grep -q ready "$BENCH_WORK/fake.out" || bench_die "the fake emulator didn't start: $(cat "$BENCH_WORK/fake.out")"
shot="$root/shot.png"
builds=("$BENCH_SIMEE")
[ -n "$baseline" ] && builds+=("$baseline")
label() { if [ -z "$baseline" ]; then echo simee; elif [ "$1" = "$BENCH_SIMEE" ]; then echo after; else echo before; fi; }
# median_ms NAME: the median of hyperfine's export $BENCH_WORK/NAME.json, in ms.
median_ms() { python3 -I -c 'import json, sys; print(f"{json.load(open(sys.argv[1]))["results"][0]["median"] * 1000:.2f}")' "$BENCH_WORK/$1.json"; }
time_one() {
  hyperfine -N -w 5 -r "$runs" --export-json "$BENCH_WORK/$1.json" "$2" >"$BENCH_WORK/$1.log" 2>&1 || {
    cat "$BENCH_WORK/$1.log" >&2
    return 1
  }
}
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  time_one true /bin/true && bench_sample floor "/bin/true, median ms" "$(median_ms true)"
  order=("${builds[@]}")
  [ $((BENCH_ROUND % 2)) = 0 ] && [ ${#builds[@]} = 2 ] && order=("${builds[1]}" "${builds[0]}")
  for bin in "${order[@]}"; do
    a=$(label "$bin")
    sock="$SOCK_DIR/$a.sock"
    rm -f "$sock"
    serve_start "$bin" "$sock"
    export SIMEE_SOCKET=$sock
    SIMEE_REQUIRE_SERVER=1 "$bin" screenshot "$avd" "$shot" || bench_die "$a: the screenshot wasn't forwarded"
    for step in "version:--version" "help:help" "screenshot:screenshot $avd $shot"; do
      name=${step%%:*}
      if time_one "$a-$name" "$bin ${step#*:}"; then
        bench_sample "$a" "simee $name, median ms" "$(median_ms "$a-$name")"
      else
        bench_sample "$a" "simee $name, median ms" failed
      fi
    done
    unset SIMEE_SOCKET
    bench_stop_pid "$SERVE_PID"
  done
done
bench_finish "before,after,simee,floor" "hyperfine -N, $runs runs after 5 warm-ups per command per round; screenshot forwarded to simee serve, a fake emu console behind it."
