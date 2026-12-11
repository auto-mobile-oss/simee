#!/usr/bin/env bash
# A memory balloon target per Android device (#2719): the emu process's footprint a while after boot,
# without the balloon, with free page reporting alone and with an explicit target, and what the
# target costs the guest.
#
#   scripts/bench/android-balloon.sh [--image DIR] [--port N] [--avd-home DIR] [--arms "off reporting 512 1024"]
#                                    [--wait S] [--simee BIN] [--emu BIN] [--rounds N] [--quick] [--out DIR]
#
# One API 36 clone of the image's golden per arm and round (4 vCPUs, 2 GB, emu -no-window), booted
# one at a time, the arms' order rotating by round. Arms: `off` (no -balloon), `reporting`
# (-balloon, no target: free page reporting alone), and a number N (-balloon, then once the device
# settles `memory {target_mib: N}`, as `boot {balloon_mib: N}` does). Per boot:
#   - footprint, MB: the `Footprint:` line of `footprint --noCategories -f bytes <emu pid>` --wait s
#     (300) after sys.boot_completed
#   - lowmemorykiller kills in logcat: all of them, and those after the inflate (just before the
#     target is set, to the end), and the guest's available memory (`memory`'s guest.available_bytes)
#   - the first app launch after the inflate: `am start -W` of Settings, TotalTime in ms
# Needs macOS's `footprint`. --quick: one round, --wait 30, arms off and 512. The clones are
# deleted at the end; the golden stays (it is simee's cache).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/google_apis/arm64-v8a
port=5720
avd_home=""
rm_home=0
arms=""
wait_s=""
while [ $# -gt 0 ]; do
  case $1 in
    --image)
      image=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --wait)
      wait_s=$2
      shift 2
      ;;
    --avd-home)
      avd_home=$2
      shift 2
      ;;
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    --emu)
      BENCH_EMU=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  wait_s=${wait_s:-30}
  arms=${arms:-"off 512"}
fi
wait_s=${wait_s:-300}
arms=${arms:-"off reporting 256 512 768 1024"}
for a in $arms; do
  case $a in off | reporting | [0-9]*) ;; *) bench_die "arm $a: off, reporting or a number of MiB" ;; esac
done
serial="emulator-$port"
bench_refuse_protected_port "$port"
# A private AVD home, so the golden the clones come from is built by this run'"'"'s emu (a cached one
# may predate the change under test) and the owner'"'"'s AVDs are never touched. --avd-home DIR keeps one.
if [ -z "$avd_home" ]; then
  avd_home=$(mktemp -d /tmp/sbavd.XXXXXX)
  rm_home=1
fi
export ANDROID_AVD_HOME=$avd_home
android_env
export ANDROID_HOME
command -v footprint >/dev/null 2>&1 || bench_skip "no footprint(1): this benchmark reads macOS's per-process footprint"
image_dir "$image"
android_port "$port"
[ "$rm_home" = 1 ] && bench_on_exit rm -rf "$avd_home"
bench_start android-balloon
simee_ready
emu_ready
sock_dir
serve_start "$BENCH_SIMEE" "$SOCK_DIR/s.sock"

call() {
  with_timeout "$BENCH_SIMEE" call "$1" "$2" --socket "$SOCK_DIR/s.sock"
}
adb_sh() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" 2>/dev/null | tr -d '\r'; }
lmk() { adb_sh logcat -d | grep -c -i 'lowmemorykiller\|lmkd.*kill'; }
# footprint_mb PID: the Footprint figure of its header line ("name [pid]: 64-bit    Footprint: N B"), in MB.
footprint_mb() {
  footprint --noCategories -f bytes "$1" 2>/dev/null | awk 'match($0, /Footprint: [0-9]+ B/) { split(substr($0, RSTART, RLENGTH), a, " "); printf "%.0f\n", a[2] / 1048576; exit }'
}

# boot_arm ARM: one clone, booted once and measured.
boot_arm() {
  local arm=$1 fp avd="bench-bal-$$-$BENCH_ROUND-$1" dev flags=() t0 k0 k1 avail launch ready_at
  ${BENCH_BOOT_PREFIX:-} true || bench_die "the boot gate refused the boot of $avd (exit $?)"
  AVD_GOLDEN=1 avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  dev="\"platform\":\"android\",\"device\":\"$avd\""
  [ "$arm" = off ] || flags=(-balloon)
  android_boot emu "$avd" "$port" "$BENCH_WORK/boot-$BENCH_ROUND-$arm.log" ${flags[@]+"${flags[@]}"} || bench_die "$avd didn't boot ($arm)"
  ready_at=$(now)
  call settle "{$dev,\"timeout_s\":300}" >"$BENCH_WORK/settle.json" 2>&1 || {
    android_stop "$BOOT_PID" "$port"
    bench_die "settle $avd failed: $(cat "$BENCH_WORK/settle.json")"
  }
  k0=$(lmk)
  case $arm in
    off | reporting) ;;
    *)
      call memory "{$dev,\"target_mib\":$arm}" >"$BENCH_WORK/target.json" 2>&1 || bench_log "memory target $arm failed on $avd: $(cat "$BENCH_WORK/target.json")"
      ;;
  esac
  t0=$(now)
  launch=$(adb_sh am start -W -a android.settings.SETTINGS | awk -F': *' '/TotalTime/ { print $2; exit }')
  # The rest of the wait: --wait s after sys.boot_completed.
  while awk -v w="$wait_s" -v s="$(since "$ready_at" 3)" 'BEGIN { exit !(s < w) }'; do sleep 1; done
  fp=$(footprint_mb "$BOOT_PID")
  [ -n "$fp" ] && bench_sample "$arm" "footprint, MB" "$fp"
  call memory "{$dev}" >"$BENCH_WORK/memory.json" 2>&1 || bench_log "memory failed on $avd"
  cp "$BENCH_WORK/memory.json" "$BENCH_OUT/android-balloon-$$-$BENCH_ROUND-$arm-memory.json"
  avail=$(python3 -I -c 'import json, sys
try:
    g = json.load(open(sys.argv[1])).get("guest") or {}
    a = g.get("available_bytes")
    print("" if a is None else "%.0f" % (a / 1048576))
except Exception:
    print("")' "$BENCH_WORK/memory.json")
  k1=$(lmk)
  bench_sample "$arm" "lowmemorykiller kills, count" "$k1"
  bench_sample "$arm" "lowmemorykiller kills after the inflate, count" "$((k1 - k0))"
  [ -n "$avail" ] && bench_sample "$arm" "guest available memory, MB" "$avail"
  [ -n "$launch" ] && bench_sample "$arm" "first app launch after the inflate, ms" "$launch"
  android_stop "$BOOT_PID" "$port"
  avd_delete "$avd"
}

note() { echo "Image $IMAGE_DIR, 4 vCPUs, 2 GB, AVDs $AVD_MODE; one boot at a time, footprint ${wait_s} s after sys.boot_completed, arms rotated by round ($arms). Answers: $BENCH_OUT/android-balloon-$$-*.json."; }
arm_cols=$(echo "$arms" | tr ' ' ',')
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  # Rotate the arms by the round, so no arm always boots first.
  read -r -a list <<<"$arms"
  n=${#list[@]}
  for i in $(seq 0 $((n - 1))); do boot_arm "${list[$(((i + BENCH_ROUND - 1) % n))]}"; done
  bench_checkpoint "$arm_cols" "$(note)"
done
bench_finish "$arm_cols" "$(note)"
