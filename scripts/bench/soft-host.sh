#!/usr/bin/env bash
# What a host without KVM and without a GPU (a cloud agent's VM, a CI container) can do with simee:
# the release build of emu, a boot with the guest's CPU emulated, what a booted device costs idle, and
# how fast a screenshot comes back.
#
# The guest runs on simee's own x86-64 CPU, as `emu -avd` runs it on such a host. Runs before that was
# the default (#4841) ran it in QEMU's TCG; to repeat one, give the last release with QEMU, v0.6.0:
# EMU_X86_BOARD=qemu EMU_QEMU=<qemu-system-x86_64> soft-host.sh --emu <its emu> --simee <its simee>. The
# note under the table says what ran the guest.
#
#   scripts/bench/soft-host.sh [--cache DIR] [--image DIR] [--memory MB]
#                              [--lcd WxH@DPI] [--port N] [--calls N] [--emu BIN] [--simee BIN]
#                              [--skip-build] [--skip-boot] [--no-cold] [--no-quiet-gate]
#                              [--rounds N] [--quick] [--out DIR]
#
# Phases, each round where it says so:
#   host     scripts/bench/host-profile.sh, at the start and the end, beside the results
#            (<out>/soft-host-<time>.profile.json and .profile-end.json)
#   build    each round, into an empty CARGO_TARGET_DIR: `cargo build --release -p simee-emu`
#            (wall seconds, and CPU seconds, which load can't inflate), `-p simee` on top of it, and
#            the rebuild after touching apps/emu/src/main.rs. Dependencies are fetched first, untimed.
#            The binaries of the last round are the ones the boot phase runs.
#   image    once, when the system image isn't in --cache's SDK: `emu -provision` (a download from
#            Google's repository: no credentials) and the renderer. Its time is network-bound.
#   boot     each round, a new AVD (4 vCPUs, --memory MB, default 1536) under `emu -avd -accel off`:
#            a cold boot (the first of the new userdata; --no-cold skips it), then a warm boot with
#            launch until adb lists the device, until sys.boot_completed, peak RSS, steal over the
#            boot (the host's /proc/stat), host CPU 60-120 s and 240-300 s after the boot (cores of
#            emu's process tree), settled RSS, then the time per step through `simee serve` (tap,
#            screenshot, tap and screenshot: scripts/ios-step-bench.py, --calls each) and
#            `adb exec-out screencap` (5 calls: it can take seconds).
#
# The host must be quiet: this script waits for the quiet-host gate (scripts/bench/quiet.sh, #468:
# a 1-minute load below 0.5 per CPU, no foreign emulators or compilers) before it starts and again
# before each build round after the first and before each round of boots, and
# exits 4 when the host stays busy (BENCH_QUIET_WAIT s, 300). --no-quiet-gate runs anyway and says so
# loudly: those numbers are not for publishing. On a host that is somebody's workstation, an agent
# is the load: don't work in the same VM while it measures.
#
# Everything it downloads or builds lands in --cache (default ~/.cache/simee-bench: sdk/);
# nothing else on the host is touched, and the AVDs it creates are deleted by their own name.
# Phases that can't run say why and the run goes on: no network for the image, less than the free
# disk a phase needs. The note under the table lists them.
#
# On a host with a usable /dev/kvm this still boots with `-accel off`, what a host without KVM does.
# --quick: one round, short idle windows, 5 calls (a smoke test, not a number).
# --skip-boot: build only (no image). Needs x86_64 Linux, python3, perl, curl, and cargo unless --emu and --simee are given.
# Reproduces docs/research/cloud-hosts.md; the boot and idle rows are the ones of
# scripts/bench/api-steps.sh --android, taken the way a user starts a device.
set -uo pipefail
# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"

cache=${SIMEE_BENCH_CACHE:-${HOME:-${TMPDIR:-/tmp}}/.cache/simee-bench}
image=system-images/android-36/default/x86_64
memory=1536
lcd=720x1280@320
port=5720
calls=20
skip_build=0
skip_boot=0
cold=1
BENCH_EMU=${BENCH_EMU:-}
BENCH_SIMEE=${BENCH_SIMEE:-}
while [ $# -gt 0 ]; do
  case $1 in
    --cache)
      cache=$2
      shift 2
      ;;
    --image)
      image=$2
      shift 2
      ;;
    --memory)
      memory=$2
      shift 2
      ;;
    --lcd)
      lcd=$2
      shift 2
      ;;
    --port)
      port=$2
      shift 2
      ;;
    --calls)
      calls=$2
      shift 2
      ;;
    --emu)
      BENCH_EMU=$2
      shift 2
      ;;
    --simee)
      BENCH_SIMEE=$2
      shift 2
      ;;
    --skip-build)
      skip_build=1
      shift
      ;;
    --skip-boot)
      skip_boot=1
      shift
      ;;
    --no-cold)
      cold=0
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
[ "$BENCH_QUICK" = 1 ] && calls=5
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then bench_skip "software mode is measured on x86_64 Linux"; fi
if [ -z "$BENCH_EMU" ] && ! command -v cargo >/dev/null; then bench_skip "no cargo (or give --emu and --simee)"; fi
NOTES=()
note() {
  NOTES+=("$*")
  bench_log "NOTE: $*"
}

free_gb() { df -Pk "$1" | awk 'NR == 2 { printf "%d\n", $4 / 1048576 }'; }
# need_disk GB WHAT: returns 1, with a note, when the filesystem of $cache has less free.
need_disk() {
  local have
  have=$(free_gb "$cache")
  [ "$have" -ge "$1" ] && return 0
  note "$2 needs about $1 GB free on $cache's filesystem and it has $have GB: skipped"
  return 1
}

# The shared quiet gate (lib.sh's bench_gate: load, foreign emulators and compilers, thermal, power)
# before a phase after the first; bench_start runs the first. --no-quiet-gate skips it, loudly.
soft_gate() {
  [ "$BENCH_QUIET_GATE" = 0 ] && bench_log "WARNING: --no-quiet-gate: the host may be busy; these numbers are not for publishing"
  bench_gate
}

# CPU time counters of the whole host, for steal: "steal total" jiffies since boot.
stat_now() { awk '/^cpu / { t = 0; for (i = 2; i <= 9; i++) t += $i; print $9, t }' /proc/stat; }
steal_pct() {
  awk -v a="$1" -v b="$2" 'BEGIN { split(a, x, " "); split(b, y, " "); t = y[2] - x[2]; printf "%.2f", t ? 100 * (y[1] - x[1]) / t : 0 }'
}
# cpu_window PID SECONDS: cores used by PID's tree over SECONDS.
cpu_window() {
  local c0 c1 t0
  c0=$(cpu_s "$1")
  t0=$(now)
  sleep "$2"
  c1=$(cpu_s "$1")
  awk -v a="$c0" -v b="$c1" -v d="$(since "$t0" 3)" 'BEGIN { printf "%.2f", (b - a) / d }'
}

# --- host --------------------------------------------------------------------------------------
stamp=$(date +%Y%m%d-%H%M%S)
mkdir -p "$BENCH_OUT" "$cache"
bench_refuse_protected_port "$port"
# This checkout's emu refuses a QEMU: say so before the build rounds (about 25 minutes), not after.
if [ "$skip_boot" = 0 ] && [ -z "$BENCH_EMU" ] && { [ "${EMU_X86_BOARD:-}" = qemu ] || [ -n "${EMU_QEMU:-}" ]; }; then
  bench_die "v0.6.0 was the last emu with QEMU: unset EMU_X86_BOARD and EMU_QEMU, or give v0.6.0's emu and simee with --emu and --simee"
fi
bench_start soft-host
"$BENCH_DIR/host-profile.sh" >"$BENCH_OUT/soft-host-$stamp.profile.json" || bench_log "host-profile.sh failed"
mkdir -p "$BENCH_WORK/bin"
bench_log "host profile: $BENCH_OUT/soft-host-$stamp.profile.json"
if [ -e /dev/kvm ] && [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
  note "/dev/kvm is usable on this host; the boots still run with -accel off"
fi
run_stat0=$(stat_now)

# --- build -------------------------------------------------------------------------------------
if [ "$skip_build" = 0 ] && [ -z "$BENCH_EMU" ]; then
  (cd "$BENCH_REPO" && cargo fetch --locked >"$BENCH_WORK/fetch.log" 2>&1) || bench_die "cargo fetch failed; see $BENCH_WORK/fetch.log"
  need_disk 3 "the release build" || skip_build=1
fi
if [ "$skip_build" = 0 ] && [ -z "$BENCH_EMU" ]; then
  target="$BENCH_WORK/target"
  for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
    [ "$BENCH_ROUND" -gt 1 ] && soft_gate
    rm -rf "$target"
    read -r wall cpu rc < <(cd "$BENCH_REPO" && CARGO_TARGET_DIR=$target cpu_timed cargo build --locked --release -p simee-emu)
    cp "$BENCH_WORK/cpu_timed.log" "$BENCH_WORK/build-emu-$BENCH_ROUND.log"
    [ "${rc:-1}" = 0 ] || {
      tail -20 "$BENCH_WORK/build-emu-$BENCH_ROUND.log" >&2
      bench_die "cargo build --release -p simee-emu failed"
    }
    bench_sample emu "cold release build of emu, wall s" "$wall"
    bench_sample emu "cold release build of emu, CPU s" "$cpu"
    read -r wall cpu rc < <(cd "$BENCH_REPO" && CARGO_TARGET_DIR=$target cpu_timed cargo build --locked --release -p simee)
    [ "${rc:-1}" = 0 ] || bench_die "cargo build --release -p simee failed; see $BENCH_WORK/cpu_timed.log"
    bench_sample emu "then the simee CLI on top, wall s" "$wall"
    touch "$BENCH_REPO/apps/emu/src/main.rs"
    read -r wall cpu rc < <(cd "$BENCH_REPO" && CARGO_TARGET_DIR=$target cpu_timed cargo build --locked --release -p simee-emu)
    [ "${rc:-1}" = 0 ] || bench_die "the rebuild failed; see $BENCH_WORK/cpu_timed.log"
    bench_sample emu "rebuild of emu after touching main.rs, wall s" "$wall"
    cp "$target/release/emu" "$target/release/simee" "$BENCH_WORK/bin/"
    bench_log "target dir: $(du -sm "$target" | cut -f1) MB"
    rm -rf "$target"
  done
  BENCH_EMU="$BENCH_WORK/bin/emu"
  BENCH_SIMEE="$BENCH_WORK/bin/simee"
fi

boot_ok=1
[ "$skip_boot" = 0 ] || boot_ok=0

# --- the image ---------------------------------------------------------------------------------
if [ "$boot_ok" = 1 ]; then
  if [ -z "$BENCH_EMU" ]; then
    (cd "$BENCH_REPO" && cargo build -q --locked --release -p simee-emu -p simee) || bench_die "cargo build failed"
    BENCH_EMU="$BENCH_REPO/target/release/emu"
    BENCH_SIMEE="$BENCH_REPO/target/release/simee"
  fi
  [ -n "$BENCH_SIMEE" ] || BENCH_SIMEE="$(dirname "$BENCH_EMU")/simee"
  [ -x "$BENCH_SIMEE" ] || {
    note "no simee binary next to $BENCH_EMU (--simee): the boot phase did not run"
    boot_ok=0
  }
fi
if [ "$boot_ok" = 1 ]; then
  export ANDROID_HOME="$cache/sdk" ANDROID_SDK_ROOT="$cache/sdk"
  mkdir -p "$ANDROID_HOME"
  sysdir=$ANDROID_HOME/$image
  case $image in /*) sysdir=$image ;; *) ;; esac
  if [ ! -f "$sysdir/system.img" ] || [ ! -x "$ANDROID_HOME/platform-tools/adb" ]; then
    api=$(printf '%s\n' "$image" | sed -n 's|.*android-\([0-9][0-9]*\)/.*|\1|p')
    tag=$(basename "$(dirname "$image")")
    abi=$(basename "$image")
    if [ -z "$api" ] || ! need_disk 4 "provisioning the system image"; then
      boot_ok=0
    else
      bench_log "provisioning API $api $tag $abi into $ANDROID_HOME"
      t0=$(now)
      if "$BENCH_EMU" -provision "$api" -tag "$tag" -abi "$abi" >"$BENCH_WORK/provision.log" 2>&1; then
        BENCH_ROUND=1
        bench_sample emu "image and platform-tools download (one run, network-bound), s" "$(since "$t0" 1)"
      else
        tail -5 "$BENCH_WORK/provision.log" >&2
        note "provisioning the image failed (no network, or no space): the boot phase did not run"
        boot_ok=0
      fi
    fi
  fi
fi
if [ "$boot_ok" = 1 ] && { [ ! -d "$ANDROID_HOME/simee/renderer" ] || [ ! -d "$ANDROID_HOME/simee/renderer-fork" ]; }; then
  "$BENCH_EMU" -provision-renderer >"$BENCH_WORK/renderer.log" 2>&1 || {
    tail -5 "$BENCH_WORK/renderer.log" >&2
    note "provisioning the renderer failed: the boot phase did not run"
    boot_ok=0
  }
fi
[ "$boot_ok" = 1 ] && [ ! -f "$sysdir/system.img" ] && {
  note "no system image at $sysdir: the boot phase did not run"
  boot_ok=0
}

# --- boot --------------------------------------------------------------------------------------
if [ "$boot_ok" = 1 ]; then
  android_env
  IMAGE_DIR=$sysdir
  android_port "$port"
  sock_dir
  serial=emulator-$port
  arm=emu
  settle=60
  win=60
  [ "$BENCH_QUICK" = 1 ] && settle=10 && win=10
  for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
    need_disk 2 "round $BENCH_ROUND's AVD" || break
    soft_gate
    avd="bench-soft-$$-$BENCH_ROUND"
    avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory "$memory" -lcd "$lcd"
    if [ "$cold" = 1 ]; then
      BOOT_TIMEOUT=${BOOT_TIMEOUT:-2400}
      if android_boot "$arm" "$avd" "$port" "$BENCH_WORK/boot-cold-$BENCH_ROUND.log" -accel off; then
        bench_sample emu "cold boot (new userdata): launch until sys.boot_completed, s" "$BOOT_S"
        bench_sample emu "cold boot (new userdata): peak RSS of the process tree, MB" "$PEAK_RSS_MB"
      else
        bench_sample emu "cold boot (new userdata): launch until sys.boot_completed, s" "over-${BOOT_TIMEOUT}"
      fi
      android_stop "$BOOT_PID" "$port"
    fi
    BOOT_TIMEOUT=${BOOT_TIMEOUT:-2400}
    s0=$(stat_now)
    if ! android_boot "$arm" "$avd" "$port" "$BENCH_WORK/boot-warm-$BENCH_ROUND.log" -accel off; then
      bench_sample emu "warm boot: launch until sys.boot_completed, s" "over-${BOOT_TIMEOUT}"
      android_stop "$BOOT_PID" "$port"
      avd_delete "$avd"
      continue
    fi
    cpu=$(guest_cpu "$BENCH_WORK/boot-warm-$BENCH_ROUND.log")
    bench_sample emu "warm boot: steal during the boot, % of CPU time" "$(steal_pct "$s0" "$(stat_now)")"
    bench_sample emu "warm boot: launch until adb lists the device, s" "$ADB_S"
    bench_sample emu "warm boot: launch until sys.boot_completed, s" "$BOOT_S"
    bench_sample emu "warm boot: peak RSS of the process tree, MB" "$PEAK_RSS_MB"
    sleep "$settle"
    bench_sample emu "idle host CPU ${settle}-$((settle + win)) s after boot, cores" "$(cpu_window "$BOOT_PID" "$win")"
    if [ "$BENCH_QUICK" != 1 ]; then
      sleep 120
      bench_sample emu "idle host CPU 240-300 s after boot, cores" "$(cpu_window "$BOOT_PID" "$win")"
      bench_sample emu "RSS 300 s after boot, MB" "$(rss_mb "$BOOT_PID")"
    else
      bench_sample emu "RSS $((settle + win)) s after boot, MB" "$(rss_mb "$BOOT_PID")"
    fi
    bench_sample emu "steal since the boot began, % of CPU time" "$(steal_pct "$s0" "$(stat_now)")"
    # Screenshot and tap latency through `simee serve` (one connection), then adb's screencap.
    sock="$SOCK_DIR/steps.sock"
    rm -f "$sock"
    serve_start "$BENCH_SIMEE" "$sock"
    python3 -I "$BENCH_REPO/scripts/ios-step-bench.py" "$sock" "$avd" "$calls" 360 600 >"$BENCH_WORK/steps-$BENCH_ROUND.out" 2>&1
    bench_stop_pid "$SERVE_PID"
    if grep -q median "$BENCH_WORK/steps-$BENCH_ROUND.out"; then
      while IFS= read -r line; do
        step=${line%%: median*}
        ms=$(printf '%s\n' "$line" | sed -n 's/.*: median \([0-9.]*\) ms.*/\1/p')
        [ -n "$ms" ] && bench_sample emu "simee $step, median ms" "$ms"
      done <"$BENCH_WORK/steps-$BENCH_ROUND.out"
    else
      tail -5 "$BENCH_WORK/steps-$BENCH_ROUND.out" >&2
      bench_sample emu "simee screenshot, median ms" failed
    fi
    "$BENCH_ADB" -s "$serial" exec-out screencap -p >/dev/null 2>&1
    : >"$BENCH_WORK/screencap.ms"
    # A screencap can take seconds on an emulated CPU: five calls, not --calls.
    for _ in $(seq 1 5); do
      t0=$(now)
      "$BENCH_ADB" -s "$serial" exec-out screencap -p >/dev/null 2>&1
      since "$t0" 3 | awk '{ printf "%.1f\n", $1 * 1000 }' >>"$BENCH_WORK/screencap.ms"
    done
    bench_sample emu "adb exec-out screencap -p, median ms" "$(median <"$BENCH_WORK/screencap.ms")"
    android_stop "$BOOT_PID" "$port"
    avd_delete "$avd"
  done
fi
BENCH_ROUND=1
bench_sample emu "steal over the whole run, % of CPU time" "$(steal_pct "$run_stat0" "$(stat_now)")"
"$BENCH_DIR/host-profile.sh" --window 5 >"$BENCH_OUT/soft-host-$stamp.profile-end.json" || bench_log "host-profile.sh failed"
summary="Image $image, $memory MB guest, 4 vCPUs, -accel off, ${cpu:-no boot}. Host profile: soft-host-$stamp.profile.json."
[ ${#NOTES[@]} -gt 0 ] && summary="$summary Not measured or changed: $(printf '%s; ' "${NOTES[@]}")"
bench_finish emu "$summary"
