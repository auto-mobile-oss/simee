#!/usr/bin/env bash
# Google Messages off in a golden clone (#2720): the post-boot tail with Messages on and off, and the
# first `sms` to a clone that has it off.
#
#   scripts/bench/android-messages.sh [--image DIR] [--port N] [--avd-home DIR] [--simee BIN] [--emu BIN]
#                                     [--rounds N] [--quick] [--out DIR]
#
# Each round makes two clones of the image's golden (`emu -create-avd`, no -no-golden; the first
# one builds the golden, which turns Messages off before its reboot and leaves
# /data/local/tmp/simee-messages-off), boots each once under emu -no-window (4 vCPUs, 2 GB, one
# after the other, the order alternating by round), and calls `settle` the moment
# sys.boot_completed holds. Arms:
#   messages-off  the clone as it is
#   messages-on   the same, with `pm enable --user 0 com.google.android.apps.messaging` right
#                 after sys.boot_completed (before Messages' own startup, which runs about 16 s
#                 after it), standing in for a golden built before the change
# Measured per boot: the tail, `settle`'s settle_s (sys.boot_completed until the guest's processes
# stay under 10% of one core for 10 s), and the guest CPU-seconds in it (`settle`'s cpu_s). On the
# messages-off clone also the first `sms` (which turns Messages on, makes it the SMS app and waits
# for its process: ms, and whether messages_started was true) and the second.
# $BENCH_BOOT_PREFIX (a command, e.g. `boot-slot.sh --`) runs as `$BENCH_BOOT_PREFIX true` before each boot,
# so a host gate admits it (android-farm.sh). --quick: one round. The clones are deleted at the end; the golden stays (it is simee's cache).
set -uo pipefail
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/google_apis/arm64-v8a
port=5720
avd_home=""
rm_home=0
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
image_dir "$image"
android_port "$port"
[ "$rm_home" = 1 ] && bench_on_exit rm -rf "$avd_home"
bench_start android-messages
simee_ready
emu_ready
sock_dir
serve_start "$BENCH_SIMEE" "$SOCK_DIR/s.sock"
pkg=com.google.android.apps.messaging

call() {
  with_timeout "$BENCH_SIMEE" call "$1" "$2" --socket "$SOCK_DIR/s.sock"
}
adb_sh_m() { with_timeout "$BENCH_ADB" -s "$serial" shell "$1" 2>/dev/null | tr -d '\r'; }
ms_since() { awk -v s="$(since "$1" 3)" 'BEGIN { printf "%.0f", 1000 * s }'; }

# boot_arm ARM: one clone, booted once and measured.
boot_arm() {
  local arm=$1 avd="bench-msg-$$-$BENCH_ROUND-$1" dev t0 started
  ${BENCH_BOOT_PREFIX:-} true || bench_die "the boot gate refused the boot of $avd (exit $?)"
  AVD_GOLDEN=1 avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  dev="\"platform\":\"android\",\"device\":\"$avd\""
  android_boot emu "$avd" "$port" "$BENCH_WORK/boot-$BENCH_ROUND-$arm.log" || bench_die "$avd didn't boot"
  # The clone must have Messages off and the golden's marker, or the arms are the same device.
  state=$(adb_sh_m "pm list packages -d | grep -c $pkg; [ -e /data/local/tmp/simee-messages-off ] && echo marked")
  bench_sample "$arm" "Messages off at boot, with the golden's marker (1 yes, 0 no)" "$(echo "$state" | grep -c marked)"
  if [ "$arm" = messages-on ]; then
    with_timeout "$BENCH_ADB" -s "$serial" shell pm enable --user 0 "$pkg" >/dev/null 2>&1 || bench_log "pm enable $pkg failed on $avd"
  fi
  if ! call settle "{$dev,\"timeout_s\":300}" >"$BENCH_WORK/settle.json" 2>&1; then
    android_stop "$BOOT_PID" "$port"
    bench_die "settle $avd failed: $(cat "$BENCH_WORK/settle.json")"
  fi
  cp "$BENCH_WORK/settle.json" "$BENCH_OUT/android-messages-$$-$BENCH_ROUND-$arm-settle.json"
  python3 -I -c 'import json, sys
r = json.load(open(sys.argv[1]))
print("%s\t%s" % (r["settle_s"], r["cpu_s"]))' "$BENCH_WORK/settle.json" | {
    IFS=$'\t' read -r tail cpu
    bench_sample "$arm" "boot_completed until settled, s" "$tail"
    bench_sample "$arm" "guest CPU-s until settled" "$cpu"
  }
  if [ "$arm" = messages-off ]; then
    t0=$(now)
    call sms "{$dev,\"from\":\"5551234\",\"text\":\"first\"}" >"$BENCH_WORK/sms1.json" 2>&1 || bench_log "first sms failed: $(cat "$BENCH_WORK/sms1.json")"
    bench_sample "$arm" "first sms, ms" "$(ms_since "$t0")"
    cp "$BENCH_WORK/sms1.json" "$BENCH_OUT/android-messages-$$-$BENCH_ROUND-sms.json"
    started=$(tr -d ' \n' <"$BENCH_WORK/sms1.json" | grep -c '"messages_started":true')
    bench_sample "$arm" "first sms turned Messages on (1 yes, 0 no)" "$started"
    t0=$(now)
    call sms "{$dev,\"from\":\"5551234\",\"text\":\"second\"}" >"$BENCH_WORK/sms2.json" 2>&1 || bench_log "second sms failed: $(cat "$BENCH_WORK/sms2.json")"
    bench_sample "$arm" "second sms, ms" "$(ms_since "$t0")"
  fi
  android_stop "$BOOT_PID" "$port"
  avd_delete "$avd"
}

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  if [ $((BENCH_ROUND % 2)) = 1 ]; then order="messages-on messages-off"; else order="messages-off messages-on"; fi
  for arm in $order; do boot_arm "$arm"; done
  bench_checkpoint "messages-on,messages-off" "Image $IMAGE_DIR, 4 vCPUs, 2 GB, AVDs $AVD_MODE; one boot each, alternating order. messages-on is messages-off with pm enable right after sys.boot_completed. Answers: $BENCH_OUT/android-messages-$$-*.json."
done
bench_finish "messages-on,messages-off" "Image $IMAGE_DIR, 4 vCPUs, 2 GB, AVDs $AVD_MODE; one boot each, alternating order. messages-on is messages-off with pm enable right after sys.boot_completed. Answers: $BENCH_OUT/android-messages-$$-*.json."
