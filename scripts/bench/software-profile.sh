#!/usr/bin/env bash
# Android software mode (Linux without KVM): a smaller screen and a 30 Hz display, alone and
# together, on one AVD.
#
#   scripts/bench/software-profile.sh [--qemu QEMU] [--image DIR]
#                                     [--arms "default lcd540 vsync30 lite shipped"]
#                                     [--memory MB] [--settle S] [--window S] [--port N]
#                                     [--rounds N] [--quick] [--out DIR]
#
# One AVD (emu -create-avd, 4 vCPUs, --memory MB, 720x1280@320) for the whole run, deleted at the
# end. Its first boot is uncounted. Each round then boots it warm under every arm in turn (the
# order alternating between rounds), rewriting the AVD's config.ini first:
#   default  720x1280 at 320 dpi, 60 Hz (hw.lcd.vsync unset)
#   lcd540   540x960 at 240 dpi, 60 Hz
#   vsync30  720x1280 at 320 dpi, hw.lcd.vsync=30
#   lite     540x960 at 240 dpi, hw.lcd.vsync=30 (the software-lite profile)
#   shipped  an AVD of its own made by `emu -create-avd -profile software-lite` as users run it:
#            its screen is its own golden user data's (so a 6 minute boot builds that golden on
#            the first run: <avd home>/.simee-golden keeps it, and later runs clone it), and its
#            config.ini is never rewritten. Not in the default arms: it adds boots (--arms adds it).
# Boots use -no-window -no-audio -no-boot-anim -no-snapshot-save. Per boot: seconds from launch
# until sys.boot_completed and until the launcher has focus; the idle window then starts
# --settle s (240) after sys.boot_completed (the same offset for every arm; later only when the
# launcher took longer than that to take focus) and idle host CPU is the emulator's process tree's
# CPU time over --window s (60), in cores; then two runs of scripts/android-jank.sh (10 launcher
# swipes up and down over adb): the frames the launcher drew, frames per second of the run,
# janky frames, frame time percentiles and host cores while swiping; last, the process tree's
# proportional set size (shared guest RAM counted once) and its peak resident size sampled during
# the boot.
#
# The guest runs on simee's own x86-64 CPU, as `emu -avd` runs it here. --qemu QEMU, or EMU_X86_BOARD=qemu
# with EMU_QEMU, runs it in that QEMU's TCG (11.1 or newer).
#
# Needs an x86_64 Linux host with no /dev/kvm, the renderer
# (`emu -provision-renderer`) and the API 36 default x86_64 image (--image, default
# system-images/android-36/default/x86_64 under $ANDROID_HOME). --quick: one round of the default
# and lite arms with --settle 20 --window 20, a smoke test and not a number to publish.
# Reproduces docs/android.md's software-lite table, which was measured with --qemu.
set -uo pipefail
# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"
qemu=""
[ "${EMU_X86_BOARD:-}" != qemu ] || qemu=${EMU_QEMU:-missing}
image=system-images/android-36/default/x86_64
arms="default lcd540 vsync30 lite"
memory=1536
settle=""
window=""
port=5740
while [ $# -gt 0 ]; do
  case $1 in
    --qemu)
      qemu=$2
      shift 2
      ;;
    --image)
      image=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --memory)
      memory=$2
      shift 2
      ;;
    --settle)
      settle=$2
      shift 2
      ;;
    --window)
      window=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  arms="default lite"
  settle=${settle:-20}
  window=${window:-20}
fi
settle=${settle:-240}
window=${window:-60}
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then bench_skip "software mode is measured on x86_64 Linux"; fi
if [ -e /dev/kvm ]; then bench_skip "this host has /dev/kvm; software mode is for hosts without it"; fi
if [ -n "$qemu" ] && [ ! -x "$qemu" ]; then bench_skip "--qemu (or EMU_QEMU, with EMU_X86_BOARD=qemu) must name a qemu-system-x86_64, 11.1 or newer"; fi
android_env
image_dir "$image"
android_port "$port"
bench_start software-profile
emu_ready

# arm_config ARM: width height density vsync (0 leaves hw.lcd.vsync out).
arm_config() {
  case $1 in
    default) echo "720 1280 320 0" ;;
    lcd540) echo "540 960 240 0" ;;
    vsync30) echo "720 1280 320 30" ;;
    lite) echo "540 960 240 30" ;;
    *) bench_die "arm $1: expected default, lcd540, vsync30 or lite" ;;
  esac
}
# set_key FILE KEY VALUE: replaces the key's line or appends one; VALUE empty removes it.
set_key() {
  sed -i "/^$2=/d" "$1"
  [ -z "$3" ] || echo "$2=$3" >>"$1"
}
apply_arm() {
  local cfg w h d v
  cfg="$BENCH_AVD_HOME/$avd.avd/config.ini"
  read -r w h d v <<<"$(arm_config "$1")"
  set_key "$cfg" hw.lcd.width "$w"
  set_key "$cfg" hw.lcd.height "$h"
  set_key "$cfg" hw.lcd.density "$d"
  set_key "$cfg" hw.lcd.vsync "$([ "$v" = 0 ] || echo "$v")"
}
# pss_mb PID...: proportional set size of the processes and their descendants, MB.
pss_mb() {
  local p
  for p in $(tree_pids "$@"); do
    [ -r "/proc/$p/smaps_rollup" ] && awk '/^Pss:/ { s += $2 } END { print s + 0 }' "/proc/$p/smaps_rollup"
  done | awk '{ s += $1 } END { printf "%d\n", s / 1024 }'
}
# swipe_run LABEL: one scripts/android-jank.sh run, sampled. A run that failed records `failed` for
# every field (its reason is in jank.log), not a 0 from the sums below.
swipe_run() {
  local label=$1 t0 out secs frames cpu
  t0=$(now)
  out=$(BENCH_CALL_TIMEOUT=${BENCH_JANK_TIMEOUT:-300} bench_jank "$BENCH_WORK/jank.log" "emulator-$port" "$BOOT_PID") || bench_log "$a: android-jank.sh failed: $(tail -1 "$BENCH_WORK/jank.log" 2>/dev/null)"
  secs=$(since "$t0" 1)
  frames=$(jank_field frames "$out")
  cpu=$(jank_field host_cpu_pct "$out")
  bench_sample "$a" "$label: frames rendered in 20 swipes" "$frames"
  if [ "$frames" = failed ]; then
    bench_sample "$a" "$label: frames per second of the run" failed
  else
    bench_sample "$a" "$label: frames per second of the run" "$(awk -v f="$frames" -v s="$secs" 'BEGIN { printf "%.2f", f / s }')"
  fi
  bench_sample "$a" "$label: janky frames, %" "$(jank_field janky_pct "$out")"
  bench_sample "$a" "$label: frame time p50, ms" "$(jank_field p50 "$out")"
  bench_sample "$a" "$label: frame time p90, ms" "$(jank_field p90 "$out")"
  if [ "$cpu" = failed ] || [ -z "$cpu" ]; then
    bench_sample "$a" "$label: host cores while swiping" failed
  else
    bench_sample "$a" "$label: host cores while swiping" "$(awk -v c="$cpu" 'BEGIN { printf "%.2f", c / 100 }')"
  fi
}

# warm_up AVD LOG: the AVD's first boot after it was made, then a minute settling; not counted.
warm_up() {
  android_boot emu "$1" "$port" "$2" || bench_die "$1's first boot failed; see $2"
  cpu=$(guest_cpu "$2")
  bench_log "$1: first boot ${BOOT_S}s (not counted); $cpu"
  sleep 60
  android_stop "$BOOT_PID" "$port"
}

read -r -a arm_list <<<"$arms"
for a in "${arm_list[@]}"; do
  case $a in
    default | lcd540 | vsync30 | lite | shipped) ;;
    *) bench_die "arm $a: expected default, lcd540, vsync30, lite or shipped" ;;
  esac
done
# Only the arms that run are recorded (--quick runs two).
arm_csv=${arm_list[0]}
for a in "${arm_list[@]:1}"; do arm_csv+=",$a"; done
# For every emu below: the boots, and the golden's that -create-avd makes itself.
unset EMU_X86_BOARD EMU_QEMU
[ -z "$qemu" ] || export EMU_X86_BOARD=qemu EMU_QEMU="$qemu"
avd="bench-profile-$$"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory "$memory" -lcd 720x1280@320
BENCH_ROUND=0
apply_arm default
warm_up "$avd" "$BENCH_WORK/first-boot.log"
shipped_avd=""
for a in "${arm_list[@]}"; do
  if [ "$a" = shipped ]; then
    # As a user runs it: -create-avd builds (or clones) the golden user data of this screen size.
    shipped_avd="bench-profile-shipped-$$"
    if ! env ANDROID_HOME="$BENCH_SDK" ANDROID_SDK_ROOT="$BENCH_SDK" ${ANDROID_AVD_HOME:+ANDROID_AVD_HOME="$ANDROID_AVD_HOME"} \
      "$BENCH_EMU" -create-avd "$shipped_avd" -sysdir "$IMAGE_DIR" -cores 4 -memory "$memory" \
      -profile software-lite >"$BENCH_WORK/create-shipped.log" 2>&1; then
      cat "$BENCH_WORK/create-shipped.log" >&2
      bench_die "emu -create-avd -profile software-lite failed"
    fi
    bench_on_exit avd_delete "$shipped_avd"
    bench_log "created $shipped_avd: $(grep '^golden:' "$BENCH_WORK/create-shipped.log" | tail -1)"
    warm_up "$shipped_avd" "$BENCH_WORK/first-boot-shipped.log"
  fi
done

for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  order=("${arm_list[@]}")
  if [ $((BENCH_ROUND % 2)) = 0 ]; then
    order=()
    for ((i = ${#arm_list[@]} - 1; i >= 0; i--)); do order+=("${arm_list[i]}"); done
  fi
  for a in "${order[@]}"; do
    boot_avd=$avd
    if [ "$a" = shipped ]; then boot_avd=$shipped_avd; else apply_arm "$a"; fi
    t0=$(now)
    if ! android_boot emu "$boot_avd" "$port" "$BENCH_WORK/boot-$BENCH_ROUND-$a.log"; then
      bench_sample "$a" "warm boot: launch until sys.boot_completed, s" never
      android_stop "$BOOT_PID" "$port"
      continue
    fi
    booted=$(now)
    bench_sample "$a" "warm boot: launch until sys.boot_completed, s" "$BOOT_S"
    bench_sample "$a" "warm boot: launch until the launcher has focus, s" "$(launcher_s "emulator-$port" "$t0" 120)"
    # The window starts $settle s after sys.boot_completed, whatever the launcher took.
    sleep "$(awk -v spent="$(since "$booted" 3)" -v settle="$settle" 'BEGIN { r = settle - spent; print (r > 0 ? r : 0) }')"
    c0=$(cpu_s "$BOOT_PID")
    w0=$(now)
    sleep "$window"
    c1=$(cpu_s "$BOOT_PID")
    w=$(since "$w0" 3)
    bench_sample "$a" "idle host cores (${settle} s after sys.boot_completed, over ${window} s)" \
      "$(awk -v a="$c0" -v b="$c1" -v w="$w" 'BEGIN { printf "%.2f", (b - a) / w }')"
    swipe_run "swipes, first run"
    swipe_run "swipes, second run"
    bench_sample "$a" "memory: process tree PSS after the swipes, MB" "$(pss_mb "$BOOT_PID")"
    bench_sample "$a" "memory: peak resident size sampled in the boot, MB" "$PEAK_RSS_MB"
    android_stop "$BOOT_PID" "$port"
  done
done
bench_finish "$arm_csv" "Image: $IMAGE_DIR, AVD 4 vCPUs, $memory MB; warm boots (one uncounted first boot) with -no-window -no-audio -no-boot-anim -no-snapshot-save; $cpu${qemu:+, $("$qemu" --version | head -1)}."
