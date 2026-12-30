#!/usr/bin/env bash
# gfxstream releases and Vulkan drivers against each other, in a booted Android on Linux with KVM (#4034).
#
#   scripts/bench/driver-compare.sh --arms "SPEC SPEC..." [--api N] [--tag TAG] [--offset N] [--settle S] [--port N]
#                                   [--rounds N] [--quick] [--no-quiet-gate] [--out DIR]
#
# SPEC is RENDERER+DRIVER, such as `pinned+lavapipe`, `simee-2026.12.29+swiftshader`, `pinned+lavapipe-26.2.8-11` or
# `google+swiftshader` (driver-compare.py's header has them all). A third part changes how emu runs: `+dmabuf` shares the
# driver's memory as dma-bufs (the host needs a /dev/udmabuf that emu may open), `+x11` gives emu an X display (Xvfb, started
# here) and `+software` boots with `-accel off`, on simee's own CPU. The same spec twice is a check of the benchmark
# itself: it should find no difference. Releases come from auto-mobile-oss/gfxstream and auto-mobile-oss/mesa with `gh`,
# each archive checked against its release's SHA256SUMS, and are laid over a copy of the renderer `emu -provision-renderer`
# installed.
#
# Each round boots a new AVD per arm (API 36 `default` unless told otherwise; 4 vCPUs, 2 GB, 720x1280), one arm later in
# each round (--offset starts later in the first, for several runners). For each boot:
#   - the loaded renderer and driver are the arm's files, by SHA-256 from /proc/<emu>/maps, or the round has a problem;
#   - after --settle s (45), Settings scrolled 10 times with HWUI on GL and then on Vulkan: emu's own CPU per frame (the
#     process without its vCPU threads: the renderer, the driver and the devices), all CPU, frames, frame times;
#   - 6 quick starts and force-stops of a Vulkan app;
#   - screenshots, Android's crash log and emu's exit status, in <out>/evidence.
# With BENCH_DEADLINE (seconds since the epoch) no round starts that wouldn't end before it.
# A core dump in $DRIVER_COMPARE_CORES (the kernel's core_pattern has to point there) is turned into a backtrace with gdb.
#
# Exit status 1 when a round had a problem; the result is written all the same. driver-compare.py report compares the
# results of one or more runners. A hosted runner's numbers never go in docs/benchmarks.md.
set -uo pipefail
. "$(dirname "$0")/lib.sh"
specs="" api=36 tag=default settle=45 port=5700 offset=0
while [ $# -gt 0 ]; do
  case $1 in
    --arms | --api | --tag | --settle | --port | --offset)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --arms) specs=$2 ;;
        --api) api=$2 ;;
        --tag) tag=$2 ;;
        --settle) settle=$2 ;;
        --port) port=$2 ;;
        *) offset=$2 ;;
      esac
      shift 2
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
case "$api$settle$port$offset$BENCH_ROUNDS" in *[!0-9.]*) bench_die "--api, --settle, --port, --offset and --rounds take numbers" ;; *) ;; esac
case $tag in '' | *[!A-Za-z0-9_-]*) bench_die "--tag $tag: expected an image tag such as google_apis" ;; *) ;; esac
read -r -a spec_list <<<"$specs"
plan=$(python3 -I "$BENCH_DIR/driver-compare.py" arms ${spec_list[@]+"${spec_list[@]}"}) || exit 2
[ "$(uname -s)" = Linux ] || bench_skip "it needs Linux with KVM"
if grep -qv 'software$' <<<"$plan"; then [ -w /dev/kvm ] || bench_skip "no writable /dev/kvm"; fi
if grep -q 'dmabuf$' <<<"$plan"; then [ -w /dev/udmabuf ] || bench_skip "no writable /dev/udmabuf"; fi
if grep -q 'x11$' <<<"$plan"; then command -v Xvfb >/dev/null || bench_skip "no Xvfb"; fi
android_env
image_dir "system-images/android-$api/$tag/x86_64"
android_port "$port"
bench_start driver-compare
emu_ready
simee_ready
serial=emulator-$port
evidence="$BENCH_OUT/evidence"
mkdir -p "$evidence"
bad=0 problems=0
problem() {
  bad=$((bad + 1)) problems=$((problems + 1))
  echo "round $BENCH_ROUND $ARM: $*" | tee -a "$evidence/problems.txt" >&2
}
sh_() { with_timeout "$BENCH_ADB" -s "$serial" shell "$@" 2>/dev/null | tr -d '\r'; }

# --- the arms' renderers -----------------------------------------------------------------------
# fetch REPO TAG ASSET DIR: a release's archive, checked against the release's SHA256SUMS, unpacked in DIR.
fetch() {
  local sum
  mkdir -p "$4/unpacked"
  gh release download "$2" --repo "$1" --pattern "$3" --pattern SHA256SUMS --dir "$4" || bench_die "no $3 in $1's release $2"
  sum=$(grep -E "^[0-9a-f]{64} [ *]$3\$" "$4/SHA256SUMS") || bench_die "$1 $2: SHA256SUMS has no line for $3"
  (cd "$4" && sha256sum --quiet -c - <<<"$sum") || bench_die "$1 $2: $3 doesn't match its SHA-256"
  tar -xzf "$4/$3" -C "$4/unpacked" || bench_die "$3 doesn't unpack"
}
# lay FROM FILE TO: the FILE unpacked under FROM replaces the one in TO.
lay() {
  local from
  from=$(find "$1" -type f -name "$2" | head -1)
  [ -n "$from" ] || bench_die "no $2 in $1"
  rm -f "$3/$2"
  cp "$from" "$3/$2"
}
"$BENCH_EMU" -provision-renderer >&2 || bench_die "emu -provision-renderer failed"
google=$(find "$BENCH_SDK/simee/renderer" -mindepth 2 -maxdepth 2 -type d -name lib64 2>/dev/null | sort | tail -1)
marker=$(find "$BENCH_SDK/simee/renderer-fork" -name fork.properties 2>/dev/null | sort | tail -1)
pinned=${marker%/*}
labels=() libs=() gpus=() modes=()
while IFS=$'\t' read -r label renderer driver release mode; do
  dir="$BENCH_WORK/arms/${label%%:*}"
  mkdir -p "$dir"
  if [ "$renderer" = google ]; then
    [ -n "$google" ] || bench_die "$label: Google's renderer isn't installed"
    lib64=$google
  else
    [ -n "$marker" ] || bench_die "$label: simee's renderer isn't installed"
    # A copy with its marker: emu sets lavapipe up only beside one.
    cp -RL "$pinned/lib64" "$marker" "$dir/"
    lib64="$dir/lib64"
    if [ "$renderer" != pinned ]; then
      fetch auto-mobile-oss/gfxstream "$renderer" "gfxstream-backend-$renderer-linux-x86_64.tar.gz" "$dir/gfxstream"
      lay "$dir/gfxstream/unpacked" libgfxstream_backend.so "$lib64"
    fi
    if [ "$release" != - ]; then
      fetch auto-mobile-oss/mesa "$release" "$release-linux-x86_64.tar.gz" "$dir/mesa"
      lay "$dir/mesa/unpacked" libvulkan_lvp.so "$lib64/vulkan"
    fi
  fi
  case $driver in lavapipe) so=libvulkan_lvp.so ;; *) so=libvk_swiftshader.so ;; esac
  [ -f "$lib64/vulkan/$so" ] || bench_die "$label: no $so in $lib64/vulkan"
  sha256sum "$lib64/libgfxstream_backend.so" "$lib64/vulkan/$so" | sed "s|^|$label |" >>"$evidence/facts.txt"
  labels+=("$label") libs+=("$lib64") gpus+=("$driver") modes+=("$mode")
done <<<"$plan"

# An X display for the arms that have one, for as long as the script runs.
xdisplay=:97
if [[ " ${modes[*]} " == *" x11 "* ]]; then
  Xvfb "$xdisplay" -screen 0 1280x1024x24 -nolisten tcp >"$evidence/xvfb.txt" 2>&1 &
  bench_track $! Xvfb
  for _ in $(seq 1 50); do
    [ -S "/tmp/.X11-unix/X${xdisplay#:}" ] && break
    sleep 0.1
  done
  [ -S "/tmp/.X11-unix/X${xdisplay#:}" ] || bench_die "Xvfb didn't start: $(tail -1 "$evidence/xvfb.txt")"
fi

# --- one boot ----------------------------------------------------------------------------------
all_cpu() { sed 's/^.*) //' "/proc/$BOOT_PID/stat" 2>/dev/null | awk -v t="$(getconf CLK_TCK)" '{ printf "%.2f", ($12 + $13) / t }'; }
vcpu_cpu() { cat "/proc/$BOOT_PID/task"/*/stat 2>/dev/null | awk -v t="$(getconf CLK_TCK)" '/\(vcpu/ { sub(/^.*\) /, ""); n += $12 + $13 } END { printf "%.2f", n / t }'; }
# loaded FILE WANT: the library FILE this emu has mapped is WANT, byte for byte.
loaded() {
  local got
  got=$(awk -v f="/$1" 'substr($6, length($6) - length(f) + 1) == f { print $6; exit }' "/proc/$BOOT_PID/maps" 2>/dev/null)
  if [ -z "$got" ]; then
    problem "no $1 loaded"
  elif [ "$(sha256sum <"$got")" != "$(sha256sum <"$2")" ]; then
    problem "loaded $got, not the arm's $1"
  fi
}
app=com.android.settings activity=com.android.settings/.Settings
# perf_start and perf_stop NAME: where emu's CPU goes during a scroll (PERF_BIN).
perf_pid=""
perf_start() {
  "$PERF_BIN" record -q -F 499 -g -p "$BOOT_PID" -o "$BENCH_WORK/$shot-$1.data" >"$evidence/$shot-$1-perf.txt" 2>&1 &
  perf_pid=$!
}
perf_stop() {
  local by d="$BENCH_WORK/$shot-$1.data"
  kill -INT "$perf_pid"
  wait "$perf_pid"
  for by in dso comm,dso comm,dso,symbol; do
    "$PERF_BIN" report --force -i "$d" --no-children -g none --sort "$by" --stdio 2>>"$evidence/$shot-$1-perf.txt" | grep -vE '^(#|$)' | head -200 >"$evidence/$shot-$1-by-${by//,/-}.txt"
  done
  rm -f "$d"
}
alive() { kill -0 "$BOOT_PID" 2>/dev/null || { problem "emu died in: $1" && false; }; }
# scroll NAME HWUI: Settings, restarted on that HWUI pipeline, scrolled through the display socket. Fails when emu dies.
scroll() {
  local name=$1 a0 v0 t0 a v t stats frames pipe p i lost=0
  sh_ setprop debug.hwui.renderer "$2"
  sh_ am force-stop $app
  sh_ am start -W -n $activity >/dev/null
  sleep 5
  sh_ dumpsys gfxinfo $app reset >/dev/null
  a0=$(all_cpu) v0=$(vcpu_cpu) t0=$(now)
  perf_start "${name// /-}"
  for i in 1 2 3 4 5 6 7 8 9 10; do
    alive "$name" || return 1
    with_timeout "$BENCH_SIMEE" swipe "$avd" 360 1000 360 300 >/dev/null 2>&1 || lost=$((lost + 1))
    sleep 0.7
    with_timeout "$BENCH_SIMEE" swipe "$avd" 360 300 360 1000 >/dev/null 2>&1 || lost=$((lost + 1))
    sleep 0.7
  done
  alive "$name" || return 1
  perf_stop "${name// /-}"
  [ "$lost" = 0 ] || problem "$name: $lost of 20 swipes failed"
  a=$(all_cpu) v=$(vcpu_cpu) t=$(now)
  stats=$(sh_ dumpsys gfxinfo $app)
  printf '%s\n' "$stats" >"$evidence/$shot-${name// /-}-gfxinfo.txt"
  with_timeout "$BENCH_SIMEE" screenshot "$avd" "$evidence/$shot-${name// /-}.png" >/dev/null 2>&1 || problem "$name: screenshot failed"
  pipe=$(sed -n 's/^ *Pipeline=//p' <<<"$stats" | head -1)
  frames=$(sed -n 's/^Total frames rendered: //p' <<<"$stats" | head -1)
  case $2:$pipe in skiavk:*Vulkan* | skiagl:*OpenGL*) ;; *) problem "$name ran on the pipeline '$pipe'" ;; esac
  bench_sample "$ARM" "$name: all CPU, cores" "$(awk -v a="$a0" -v b="$a" -v s="$t0" -v t="$t" 'BEGIN { printf "%.3f", (b - a) / (t - s) }')"
  bench_sample "$ARM" "$name: frames" "${frames:-failed}"
  bench_sample "$ARM" "$name: frames a second" "$(awk -v f="${frames:-0}" -v s="$t0" -v t="$t" 'BEGIN { printf "%.1f", f / (t - s) }')"
  if [ "${frames:-0}" -gt 0 ]; then
    bench_sample "$ARM" "$name: emu CPU per frame, ms" "$(awk -v a="$a0" -v b="$a" -v c="$v0" -v d="$v" -v f="$frames" 'BEGIN { printf "%.3f", ((b - a) - (d - c)) * 1000 / f }')"
  else
    problem "$name drew no frames"
    bench_sample "$ARM" "$name: emu CPU per frame, ms" failed
  fi
  for p in 50 90 99; do
    v=$(sed -n "s/^${p}th percentile: \([0-9]*\)ms.*/\1/p" <<<"$stats" | head -1)
    bench_sample "$ARM" "$name: frame time p$p, ms" "${v:-failed}"
  done
}
# compose: the same swipes over a Compose list of 500 rows (SCROLL_APK), as #4490 measured it.
compose() {
  local app=dev.simee.composesample.plain activity=dev.simee.composesample.plain/dev.simee.composesample.MainActivity
  if ! BENCH_CALL_TIMEOUT=300 with_timeout "$BENCH_ADB" -s "$serial" install -r "$SCROLL_APK" >"$evidence/$shot-install.txt" 2>&1; then
    problem "the Compose app didn't install"
    return 0
  fi
  sleep 20
  scroll "Compose scroll" skiavk
}
# home: seconds from the launch of emu until Android says the launcher is the resumed activity.
home() {
  local end=$((SECONDS + 180))
  until grep -qiE 'topResumedActivity=.*launcher' <<<"$(sh_ dumpsys activity activities)"; do
    [ $SECONDS -lt $end ] || {
      problem "no home screen in 180 s"
      bench_sample "$ARM" "home screen, s" failed
      return 0
    }
    sleep 1
  done
  bench_sample "$ARM" "home screen, s" "$(since "$BOOT_T0")"
}
# force_stops: a Vulkan app killed while it starts (#3878), then Android's crash log. Fails when emu dies.
force_stops() {
  local i
  for i in 1 2 3 4 5 6; do
    sh_ am start -n $app/.Settings >/dev/null
    sleep 0.6
    sh_ am force-stop $app
  done
  sleep 2
  alive "quick force-stops" || return 1
  [ "$(sh_ getprop sys.boot_completed)" = 1 ] || problem "Android stopped answering"
  sh_ logcat -d -b crash >"$evidence/$shot-crash.txt"
  bench_sample "$ARM" "guest crashes logged" "$(grep -cE 'FATAL EXCEPTION|Fatal signal' "$evidence/$shot-crash.txt")"
}
# cores: a backtrace of each new core dump, the crashed thread first. The core is kept beside it when it packs to 1 GB or
# less (it holds the guest's RAM).
cores() {
  local c out
  for c in "${DRIVER_COMPARE_CORES:-/nonexistent}"/*; do
    [ -f "$c" ] || continue
    out="$evidence/$shot-$(basename "$c")"
    problem "core dump $(basename "$c")"
    timeout 300 gdb -batch -ex bt -ex 'thread apply all bt 20' -ex 'info sharedlibrary' "$BENCH_EMU" "$c" >"$out.gdb.txt" 2>&1 || true
    grep -E '^#|SIG' "$out.gdb.txt" | head -20 >&2
    if ! zstd -q -T0 -f "$c" -o "$out.core.zst" || [ "$(stat -c %s "$out.core.zst")" -gt 1000000000 ]; then
      echo "$(basename "$c"): not kept" >&2
      rm -f "$out.core.zst"
    fi
    rm -f "$c"
  done
}
finish_boot() {
  local i rc=running
  if kill -0 "$BOOT_PID" 2>/dev/null; then
    "$BENCH_ADB" -s "$serial" emu kill >/dev/null 2>&1
    for i in $(seq 1 300); do
      kill -0 "$BOOT_PID" 2>/dev/null || break
      sleep 0.1
    done
  fi
  if kill -0 "$BOOT_PID" 2>/dev/null; then
    problem "still running 30 s after emu kill"
  else
    wait "$BOOT_PID"
    rc=$?
    [ "$rc" = 0 ] || problem "emu's exit status is $rc"
  fi
  echo "$BENCH_ROUND $ARM exit status: $rc" >>"$evidence/facts.txt"
  android_stop "$BOOT_PID" "$port"
  cores
  avd_delete "$avd"
  bench_sample "$ARM" problems "$problems"
}
measure() {
  local lib64=$2 gpu=$3 mode=$4 log so accel=on shared=OpaqueFd
  ARM=$1 problems=0
  local env="SIMEE_RENDERER=$lib64"
  shot="$BENCH_ROUND-${1%%:*}" avd="bench-drivers-$$-$BENCH_ROUND-${1%%:*}"
  log="$evidence/$shot-emu.log"
  avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory 2048 -lcd 720x1280@320
  case $mode in
    dmabuf) env+=,EMU_RENDERER_FEATURES=VulkanExternalMemoryMode:DmaBuf shared=DmaBuf ;;
    x11) env+=,DISPLAY=$xdisplay ;;
    software) accel=off ;;
    *) ;;
  esac
  if ! BOOT_TIMEOUT=300 android_boot "emu:$env" "$avd" "$port" "$log" -accel "$accel" -gpu "$gpu"; then
    problem "no boot"
    bench_sample "$ARM" "cold boot, s" failed
    finish_boot
    return 0
  fi
  bench_sample "$ARM" "cold boot, s" "$BOOT_S"
  home
  bench_renderer "$ARM" "$log"
  case $gpu in lavapipe) so=libvulkan_lvp.so ;; *) so=libvk_swiftshader.so ;; esac
  grep -E '^emu: (rendering on |.*guest CPU )' "$log" | sed "s|^|$BENCH_ROUND $ARM |" >>"$evidence/facts.txt"
  # Google's renderer and simee's older ones don't say how they share memory.
  if grep -q 'memory shared as' "$log" && ! grep -q "memory shared as $shared" "$log"; then problem "memory isn't shared as $shared"; fi
  if [ "$mode" = software ] && ! grep -q "guest CPU is simee's own" "$log"; then problem "the guest didn't run on simee's own CPU"; fi
  loaded libgfxstream_backend.so "$lib64/libgfxstream_backend.so"
  loaded "$so" "$lib64/vulkan/$so"
  sleep "$settle"
  with_timeout "$BENCH_SIMEE" screenshot "$avd" "$evidence/$shot-launcher.png" >/dev/null 2>&1 || problem "screenshot failed"
  bench_sample "$ARM" "memory: RSS of the process tree, MB" "$(rss_mb "$BOOT_PID")"
  scroll "GL scroll" skiagl && scroll "Vulkan scroll" skiavk && compose && force_stops
  finish_boot
}
column() { (
  IFS=,
  echo "${labels[*]}"
); }
n=${#labels[@]}
note="GitHub runner, not publishable; $(sed -n 's/^model name[^:]*: *//p' /proc/cpuinfo | head -1)"
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  bench_round_start || break
  for k in $(seq 0 $((n - 1))); do
    i=$(((k + BENCH_ROUND - 1 + offset) % n))
    measure "${labels[i]}" "${libs[i]}" "${gpus[i]}" "${modes[i]}"
  done
  bench_round_end
  bench_checkpoint "$(column)" "$note" >/dev/null
done
bench_finish "$(column)" "$note"
[ "$bad" = 0 ] || {
  echo "$bad problem(s):"
  cat "$evidence/problems.txt"
  exit 1
}
