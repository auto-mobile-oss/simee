#!/usr/bin/env bash
# Linux with KVM (GitHub's x86_64 Ubuntu runner): boot, memory, idle CPU, screenshot, frame pacing.
#
#   scripts/bench/linux-kvm.sh [--image DIR | --api N [--tag TAG]] [--cores N] [--ram MB] [--gpu MODE]
#                              [--arms "native emu stock"] [--lcd WxH@DPI] [--port N] [--settle S] [--window S]
#                              [--shots N] [--jank N] [--budget MIN] [--dry-run] [--no-quiet-gate] [--rounds N] [--quick]
#                              [--scroll-apk FILE] [--taps N] [--io] [--devices N] [--out DIR]
#
# Each arm gets a new AVD every round (emu -create-avd -no-golden, --cores vCPUs (4), --ram MB
# (2048)), booted with `-accel on` (KVM or fail, so a run that fell back to TCG is an error, never
# a slow number), then:
#   cold boot    the AVD's first boot: seconds until adb lists the device and until
#                sys.boot_completed, peak RSS of the process tree
#   warm boot    a second boot of the same AVD (the stock emulator with -no-snapshot-load, so both
#                do a full boot), the same two times, then, once --settle s (60) have passed:
#   memory       RSS and PSS of the emulator and everything under it (/proc/<pid>/smaps_rollup), MB
#   idle CPU     the tree's user + system CPU over the next --window s (60), as % of one core
#   KVM exits    how often a second the guest's CPUs left the guest over the same idle window and over the
#                Compose scroll, all of them and by kind (port I/O, MMIO, halt, a host interrupt): the kernel's
#                own counters (/sys/kernel/debug/kvm), so they mean the same for every arm. Every VM on the
#                host is in them; a runner has one. Left out where `sudo -n` can't read them
#   screenshot   --shots (30) `simee screenshot` calls (emu's arms only), each a process of its own through
#                the display socket: p50 and p95 in ms; the same for `adb exec-out screencap -p`
#                (every arm)
#   frame pacing scripts/android-jank.sh: 10 launcher app-drawer swipes up and down, then the
#                launcher's `dumpsys gfxinfo`: janky frames %, frame time p50/p90/p99; in the first
#                --jank rounds only (every round by default; 0 for none: about 45 s an arm)
#   scroll       with --scroll-apk FILE, the same swipes over a Compose list of 500 rows, in the same rounds: FILE
#                is a release build of docs/research/compose-trace/sample (its `plain` flavor)
#   tap          with --taps N, N taps on the launcher's empty workspace through `simee serve`, each timed from
#                the touch to the first frame that shows it (crates/sim-api/examples/input_latency.rs, as
#                input-latency.sh runs it): the median and p90. emu's arms only: the frames come from emu's
#                display socket, which the stock emulator doesn't have
#   disk, network  with --io, last in the round: a 256 MiB file on /data read back after the guest dropped its
#                page cache (the host's stays, so this is the virtual disk's path, not the host's disk) and copied
#                with an fsync, 20 single 4 KiB writes with an fsync each, and 200 MiB each way between the guest's
#                `nc` and a server on the host's loopback (10.0.2.2); each but the small writes the median of 3
#                after a first network transfer that isn't counted. Needs `adb root`
# then deletes the AVD.
#
# --devices N (2 or more) measures N devices at once instead, each on a new AVD of its own, and nothing from
# the screenshots on: the first boot of all N, started together, until the last has booted (and the median
# device); the same for a second boot; then after --settle the memory (RSS, PSS), and over --window the idle
# CPU and KVM exits, of all N together. A device that hasn't booted in 300 s is counted ("devices that didn't
# boot"), and that boot has no time.
#
# A boot that fails leaves what it takes to see why in <out>/failed-boots/<phase>-<round>-<arm>[-<device>]/: the emulator's
# log, the guest's console, log, kernel log and crash dumps, what adb says, the emulator's threads and (emu's arms) a screenshot.
#
# --rounds defaults to 5 here (lib.sh's default is 3). The runner's host
# profile (lscpu, memory, /dev/kvm, load) is recorded before anything is measured and merged into
# the result JSON under "runner". Also written beside it: linux-kvm-summary.md, the table.
#
# Arms: `emu` (the default; its column is `emu-kvm`), emu with QEMU running the CPU (EMU_X86_BOARD=qemu); `native`, emu on
# its own x86 board, no QEMU (EMU_X86_BOARD=native; column `emu-native`, #4812); and `stock`, the SDK
# emulator at $ANDROID_HOME/emulator/emulator (column `SDK emulator`); `stock-lavapipe` is the same with
# `-gpu lavapipe`, the software renderer emu uses. What each arm drew with is in <out>/renderers.txt. With several, each round runs every
# arm in turn, each round starting one arm later (emu, stock; stock, emu; ...), so drift on
# the runner falls on every arm alike. --api/--tag pick system-images/android-N/TAG/x86_64 (TAG
# default); --gpu MODE passes -gpu MODE to every arm's boots (emu renders on SwiftShader in software
# mode either way; the stock emulator picks its own renderer without it).
#
# --budget MIN: a wall-clock budget for the rounds (0, the default: none). A round is started only
# when the time used plus the longest round so far fits in MIN, so a slow cell stops at fewer
# rounds than --rounds, measured, instead of being cut off by the job's timeout; the first round
# always runs. Every finished round is written to the result file (the JSON and linux-kvm-summary.md)
# as it ends, so a run that is cancelled or times out anyway keeps the rounds it finished, and
# summarize.py check judges them: fewer than 3 are not publishable, as ever. A call that hangs
# (simee screenshot, adb screencap, the jank run) is killed after BENCH_CALL_TIMEOUT s (60) and
# counts as a failed call.
#
# --dry-run prints the plan (what would run, with which ports, image and timings) and exits before
# building or booting anything. --no-quiet-gate skips the quiet-host gate (scripts/bench/quiet.sh,
# when it exists): a hosted runner is never idle, so the workflow passes it and the load is
# recorded instead; these numbers are labeled "GitHub runner", never mixed into a quiet-host row.
#
# Defaults: --image system-images/android-36/default/x86_64 (emu -provision 36 -tag default -abi
# x86_64), --lcd 720x1280@320, --port 5700 (adb 5701; ports 5700 and up). Needs an x86_64 Linux host
# with a usable /dev/kvm, the renderer and, for the `emu` arm, QEMU 11 or newer ($EMU_QEMU), as
# .github/workflows/software-mode.yml sets them up. Run by .github/workflows/bench-linux.yml (all three
# arms) and .github/workflows/bench-linux-matrix.yml (native and stock, one configuration per job).
# Reproduces docs/research/linux-kvm-bench.md.
set -uo pipefail
# Provisioning downloads Android SDK packages under the Android SDK License (https://developer.android.com/studio/terms);
# this unattended script accepts it (#3029).
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/default/x86_64
lcd=720x1280@320
port=5700
settle=60
window=60
shots=30
jank=""
api=""
tag=default
cores=4
ram=2048
gpu=""
arms=emu
dry=0
budget=0
scroll_apk=""
taps=0
io=0
devices=1
scroll_activity=dev.simee.composesample.plain/dev.simee.composesample.MainActivity
BENCH_ROUNDS=5
while [ $# -gt 0 ]; do
  case $1 in
    --image)
      image=$2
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
    --settle)
      settle=$2
      shift 2
      ;;
    --window)
      window=$2
      shift 2
      ;;
    --shots)
      shots=$2
      shift 2
      ;;
    --jank)
      jank=$2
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
    --cores)
      cores=$2
      shift 2
      ;;
    --ram)
      ram=$2
      shift 2
      ;;
    --gpu)
      gpu=$2
      shift 2
      ;;
    --arms)
      arms=$2
      shift 2
      ;;
    --scroll-apk)
      scroll_apk=$2
      shift 2
      ;;
    --taps)
      taps=$2
      shift 2
      ;;
    --io)
      io=1
      shift
      ;;
    --devices)
      devices=$2
      shift 2
      ;;
    --budget)
      budget=$2
      shift 2
      ;;
    --dry-run)
      dry=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
if [ "$BENCH_QUICK" = 1 ]; then
  settle=10
  window=10
  shots=5
fi
[ -n "$jank" ] || jank=$BENCH_ROUNDS
for v in port settle window shots jank cores ram budget taps devices; do
  case ${!v} in '' | *[!0-9]*) bench_die "--$v needs a number" ;; *) ;; esac
done
if [ -n "$api" ]; then
  case $api in *[!0-9.]*) bench_die "--api $api: expected an API level such as 35" ;; *) ;; esac
  case $tag in '' | *[!a-z0-9_]*) bench_die "--tag $tag: expected an image tag such as default or google_apis" ;; *) ;; esac
  image=system-images/android-$api/$tag/x86_64
fi
[ -z "$scroll_apk" ] || [ -f "$scroll_apk" ] || bench_die "--scroll-apk $scroll_apk: no such file"
case $gpu in *[!a-z0-9_]*) bench_die "--gpu $gpu: expected a mode such as swiftshader_indirect" ;; *) ;; esac
read -r -a arm_list <<<"$arms"
[ ${#arm_list[@]} -gt 0 ] || bench_die "--arms needs one or more of emu, native and stock"
for a in "${arm_list[@]}"; do
  case $a in emu | native | native-fsync | stock | stock-lavapipe) ;; *) bench_die "--arms: $a is not emu, native, stock or stock-lavapipe" ;; esac
done
[ "$devices" -ge 1 ] || bench_die "--devices needs 1 or more"
[ "$devices" = 1 ] || [ "$io$taps$scroll_apk" = 00 ] || bench_die "--devices $devices measures boots, memory and idle CPU only: no --io, --taps or --scroll-apk"
[ "$port" -ge 5700 ] || bench_die "--port $port: benchmarks use ports 5700 and up"
for ((i = 0; i < devices; i++)); do bench_refuse_protected_port $((port + 2 * i)); done

if [ "$dry" = 1 ]; then
  cat <<EOF
linux-kvm.sh plan (dry run: nothing is built, created or booted)
  image         $image
  arms          ${arm_list[*]}$([ ${#arm_list[@]} -gt 1 ] && echo " (in turn, each round starting one arm later)")
  AVD           bench-kvm-<pid>-<round>-<arm>, one per arm per round: emu -create-avd -no-golden -cores $cores -memory $ram -lcd $lcd
  devices       $devices$([ "$devices" -gt 1 ] && echo " at once, each on its own AVD: steps 1 to 4 for all of them together, then 7")
  ports         console $port, adb $((port + 1))$([ "$devices" -gt 1 ] && echo ", to console $((port + 2 * devices - 2))")
  rounds        $BENCH_ROUNDS$([ "$budget" -gt 0 ] && echo ", fewer when ${budget} min would be exceeded (the longest round so far must fit)")
  accel         -accel on (KVM or fail)$([ -n "$gpu" ] && echo "; -gpu $gpu on every arm")
  quiet gate    $([ "$BENCH_QUIET_GATE" = 1 ] && echo "on (scripts/bench/quiet.sh, when present)" || echo "off (--no-quiet-gate): load is recorded, not gated")
  each round    1. cold boot to sys.boot_completed (adb listing time, peak RSS)
                2. stop, warm boot of the same AVD (same two times)
                3. settle ${settle} s, then RSS and PSS of the process tree
                4. idle host CPU and KVM exits a second over ${window} s
                5. ${shots} x simee screenshot (emu's arms), ${shots} x adb screencap (every arm): p50, p95
                6. scripts/android-jank.sh: janky %, frame time p50/p90/p99 (rounds 1 to $jank)$([ -n "$scroll_apk" ] && echo "; the same over the Compose list of $scroll_apk")$([ "$taps" -gt 0 ] && echo "; $taps taps to the first changed frame (emu's arms)")$([ "$io" = 1 ] && echo "; disk and network throughput")
                7. stop (console kill, then SIGINT/SIGTERM by recorded PID), delete the AVD
  results       $BENCH_OUT/linux-kvm-<time>.json (+ linux-kvm-summary.md)
  runner profile  $(uname -m) $(getconf _NPROCESSORS_ONLN) CPUs, load $(load1), /dev/kvm $([ -e /dev/kvm ] && echo present || echo absent)
EOF
  exit 0
fi

[ "$(uname -s)" = Linux ] || bench_skip "needs Linux with /dev/kvm"
if ! { [ -r /dev/kvm ] && [ -w /dev/kvm ]; }; then bench_skip "no usable /dev/kvm (the workflow's enable-kvm step opens it)"; fi
android_env
image_dir "$image"
case " ${arm_list[*]} " in *" stock"*) stock_ready ;; *) ;; esac
for ((i = 0; i < devices; i++)); do android_port $((port + 2 * i)); done
bench_start linux-kvm
emu_ready
simee_ready
if [ "$taps" -gt 0 ]; then
  bench_log "building the input_latency example"
  (cd "$BENCH_REPO" && cargo build -q --release -p simee-api --example input_latency) || bench_die "cargo build --example input_latency failed"
  sock_dir
fi

# The runner's profile, before the first measurement. Everything is read from /proc, /sys and lscpu.
profile="$BENCH_WORK/runner.json"
python3 -I - "$profile" <<'EOF'
import json, os, subprocess, sys

def sh(*cmd):
    try:
        return subprocess.run(cmd, capture_output=True, text=True, timeout=20).stdout
    except (OSError, subprocess.SubprocessError):
        return ''

lscpu = {}
for line in sh('lscpu').splitlines():
    k, _, v = line.partition(':')
    lscpu[k.strip()] = v.strip()
mem = {}
for line in open('/proc/meminfo'):
    k, _, v = line.partition(':')
    mem[k] = int(v.split()[0])
kvm = os.path.exists('/dev/kvm')
p = {
    'runner_name': os.environ.get('RUNNER_NAME', ''),
    'runner_image': os.environ.get('ImageVersion', ''),
    'github_run_url': (f"{os.environ['GITHUB_SERVER_URL']}/{os.environ['GITHUB_REPOSITORY']}/actions/runs/{os.environ['GITHUB_RUN_ID']}"
                       if os.environ.get('GITHUB_RUN_ID') else ''),
    'cpu_model': lscpu.get('Model name', ''),
    'arch': lscpu.get('Architecture', ''),
    'cpus': os.cpu_count(),
    'threads_per_core': lscpu.get('Thread(s) per core', ''),
    'hypervisor_vendor': lscpu.get('Hypervisor vendor', ''),
    'mem_total_gb': round(mem.get('MemTotal', 0) / 2**20, 1),
    'mem_available_gb': round(mem.get('MemAvailable', 0) / 2**20, 1),
    'kvm_device': kvm,
    'kernel': os.uname().release,
    'load_avg': open('/proc/loadavg').read().split()[:3],
    'top_cpu_processes': sh('ps', '-eo', 'pcpu,comm', '--sort=-pcpu').splitlines()[1:6],
}
json.dump(p, open(sys.argv[1], 'w'), indent=1)
print(json.dumps(p))
EOF
bench_log "runner profile recorded (load $(load1))"

# The arms' columns: emu keeps `emu-kvm`, the name the nightly history records.
label_of() {
  case $1 in stock) echo "SDK emulator" ;; stock-lavapipe) echo "SDK emulator on lavapipe" ;; native) echo emu-native ;; native-fsync) echo emu-native-fsync ;; *) echo emu-kvm ;; esac
}
field() { printf ' %s\n' "$2" | sed -n "s/.* $1=\([^ ]*\).*/\1/p"; }
# pss_mb PID...: proportional set size of each process and its descendants, MB.
pss_mb() {
  local p
  for p in $(tree_pids "$@"); do
    [ -r "/proc/$p/smaps_rollup" ] && awk '/^Pss:/ { s += $2 } END { print s + 0 }' "/proc/$p/smaps_rollup"
  done | awk '{ s += $1 } END { printf "%d\n", s / 1024 }'
}
# pct P: the P-th percentile (linear interpolation) of the numbers on stdin, one per line.
pct() {
  sort -n | awk -v p="$1" '{ v[NR] = $1 } END { if (!NR) exit; r = (NR - 1) * p / 100; lo = int(r); hi = (lo + 1 < NR) ? lo + 1 : lo; printf "%.1f\n", v[lo + 1] + (v[hi + 1] - v[lo + 1]) * (r - lo) }'
}
# time_calls N CMD...: runs CMD N times (output discarded) and prints each call's wall ms, one per line.
time_calls() {
  local n=$1 i t0 bad=0
  shift
  for i in $(seq 1 "$n"); do
    t0=$(now)
    if ! with_timeout "$@" >/dev/null 2>&1; then
      echo "$*: failed" >&2
      # A wedged guest answers none of them: don't wait out every call.
      bad=$((bad + 1))
      [ "$bad" -lt 3 ] || break
      continue
    fi
    bad=0
    since "$t0" 4 | awk '{ printf "%.1f\n", $1 * 1000 }'
  done
}
# kvm_exits: "all io mmio halt irq", the kernel's counts since it booted, or nothing where they can't be read.
kvm_exits() {
  sudo -n sh -c 'cd /sys/kernel/debug/kvm && cat exits io_exits mmio_exits halt_exits irq_exits' 2>/dev/null |
    awk '{ v = v (NR > 1 ? " " : "") $1 } END { if (NR == 5) print v }'
}
# exit_rates LABEL WHEN BEFORE AFTER SECONDS: a row for each kind, from two of kvm_exits' lines.
exit_rates() {
  local label=$1 when=$2 kind rate
  [ -n "$3" ] && [ -n "$4" ] || return 0
  while read -r kind rate; do
    bench_sample "$label" "KVM exits $when, ${kind//_/ }, per second" "$rate"
  done < <(printf '%s\n%s\n' "$3" "$4" | awk -v t="$5" '
    NR == 1 { split($0, a); next }
    { split("all port_I/O MMIO halt host_interrupt", k); for (i = 1; i <= 5; i++) printf "%s %.0f\n", k[i], ($i - a[i]) / t }')
}
is_stock() { [[ $1 == stock* ]]; }
# note_renderer ARM LOG: what the arm drew with and how much memory its guest got, once per arm, in <out>/renderers.txt:
# the renderer's own lines in the emulator's log, and the guest's GLES, HWUI and Vulkan choices.
note_renderer() {
  local out="$BENCH_OUT/renderers.txt"
  mkdir -p "$BENCH_OUT"
  grep -qxF "== $(label_of "$1")" "$out" 2>/dev/null && return 0
  {
    echo "== $(label_of "$1")"
    grep -iE 'Selecting Vulkan device|Graphics (Adapter|API)|Using ICD|ICD set|gpu mode|GPU emulation|Increasing RAM|swangle|swiftshader|lavapipe' "$2" | cut -c1-300 | head -20
    BENCH_CALL_TIMEOUT=20 with_timeout "$BENCH_ADB" -s "emulator-$port" shell \
      'dumpsys SurfaceFlinger | grep -m2 -E "GLES|RenderEngine"; getprop | grep -E "hwui.renderer|hardware.(egl|vulkan|gltransport)"; grep MemTotal /proc/meminfo'
  } </dev/null 2>&1 | tee -a "$out" >&2
}
gpu_args=()
[ -n "$gpu" ] && gpu_args=(-gpu "$gpu")
# arm_how ARM PHASE: how android_boot is to start ARM (arm_boot) and its own arguments (arm_args).
arm_how() {
  local arm=$1 phase=$2 how extra=()
  case $arm in
    stock | stock-lavapipe)
      how=stock
      [ "$phase" = warm ] && extra=(-no-snapshot-load)
      [ "$arm" = stock ] || extra+=(-gpu lavapipe)
      ;;
    # A QEMU that can't run: this arm must not start one.
    native) how="emu:EMU_X86_BOARD=native,EMU_QEMU=/nonexistent,SIMEE_DISK_CACHE=unsafe" ;;
    native-fsync) how="emu:EMU_X86_BOARD=native,EMU_QEMU=/nonexistent,SIMEE_DISK_CACHE=fsync" ;;
    *) how="emu:EMU_X86_BOARD=qemu${EMU_QEMU:+,EMU_QEMU=$EMU_QEMU}" ;;
  esac
  arm_boot=$how
  arm_args=(-accel on ${gpu_args[@]+"${gpu_args[@]}"} ${extra[@]+"${extra[@]}"})
}
# keep_failed_boot NAME ARM AVD PORT PID LOG: the evidence of a boot that failed, before the device is stopped.
keep_failed_boot() {
  local dir="$BENCH_OUT/failed-boots/$1"
  mkdir -p "$dir"
  cp "$6" "$dir/emulator.log"
  cp "$BENCH_AVD_HOME/$3.avd/simee/console.log" "$dir/" 2>/dev/null
  {
    with_timeout "$BENCH_ADB" devices -l
    BENCH_CALL_TIMEOUT=10 with_timeout "$BENCH_ADB" -s "emulator-$4" shell 'getprop | grep -e boot -e init.svc' 2>&1
  } >"$dir/adb.txt"
  with_timeout "$BENCH_ADB" -s "emulator-$4" root >/dev/null 2>&1
  sleep 2
  with_timeout "$BENCH_ADB" -s "emulator-$4" shell 'logcat -d -b all' >"$dir/logcat.txt" 2>&1
  with_timeout "$BENCH_ADB" -s "emulator-$4" shell 'dmesg; df /data; ls -l /data/tombstones /data/system | head -80' >"$dir/dmesg.txt" 2>&1
  # shellcheck disable=SC2016 # the guest's shell expands it
  with_timeout "$BENCH_ADB" -s "emulator-$4" shell 'for t in $(ls -t /data/tombstones/* | grep -v pb$ | head -4); do echo "== $t"; head -60 $t; done' >"$dir/tombstones.txt" 2>&1
  # shellcheck disable=SC2046 # one argument per PID
  ps -L -o pid,tid,time,stat,wchan:32,comm $(printf -- '-p %s ' $(tree_pids "$5")) >"$dir/threads.txt" 2>&1
  is_stock "$2" || BENCH_CALL_TIMEOUT=20 with_timeout "$BENCH_SIMEE" screenshot "$3" "$dir/screen.png" >"$dir/screenshot.txt" 2>&1
  bench_log "kept the failed boot's logs in $dir"
}
# boot ARM AVD PHASE: one boot with `-accel on`; records its two times and peak RSS under PHASE.
# Returns 1 on no boot.
boot() {
  local arm=$1 avd=$2 phase=$3 label log
  label=$(label_of "$arm")
  arm_how "$arm" "$phase"
  log="$BENCH_WORK/$phase-$BENCH_ROUND-$arm.log"
  if ! android_boot "$arm_boot" "$avd" "$port" "$log" "${arm_args[@]}"; then
    bench_sample "$label" "$phase boot: launch until sys.boot_completed, s" failed
    keep_failed_boot "$phase-$BENCH_ROUND-$arm" "$arm" "$avd" "$port" "$BOOT_PID" "$log"
    android_stop "$BOOT_PID" "$port"
    return 1
  fi
  [ "$arm" != emu ] || grep -q 'guest CPU on KVM' "$log" || bench_log "round $BENCH_ROUND $phase: no 'guest CPU on KVM' line in the log"
  bench_sample "$label" "$phase boot: launch until sys.boot_completed, s" "$BOOT_S"
  bench_sample "$label" "$phase boot: launch until adb lists the device, s" "$ADB_S"
  bench_sample "$label" "$phase boot: peak RSS of the process tree, MB" "$PEAK_RSS_MB"
  return 0
}
# scroll ARM LABEL: android-jank.sh's swipes over the Compose list, and the exits they cost.
scroll() {
  local arm=$1 label=$2 line="" e0 e1 u0 u1
  if ! with_timeout "$BENCH_ADB" -s "emulator-$port" install -r "$scroll_apk" >"$BENCH_WORK/install.log" 2>&1; then
    bench_log "round $BENCH_ROUND $arm: the scroll app didn't install: $(tail -1 "$BENCH_WORK/install.log")"
  else
    # Installing compiles the app and the system reads it: let that end first.
    sleep 10
    e0=$(kvm_exits)
    u0=$(cut -d' ' -f1 /proc/uptime)
    line=$(ANDROID_JANK_ACTIVITY=$scroll_activity BENCH_CALL_TIMEOUT=${BENCH_JANK_TIMEOUT:-300} bench_jank "$BENCH_WORK/jank.log" "emulator-$port" "$BOOT_PID") ||
      bench_log "round $BENCH_ROUND $arm: the scroll failed or timed out: $(tail -1 "$BENCH_WORK/jank.log" 2>/dev/null)"
    e1=$(kvm_exits)
    u1=$(cut -d' ' -f1 /proc/uptime)
    [ -z "$line" ] || exit_rates "$label" "over the Compose scroll" "$e0" "$e1" "$(awk -v a="$u0" -v b="$u1" 'BEGIN { print b - a }')"
  fi
  bench_log "round $BENCH_ROUND $arm scroll: $line"
  bench_sample "$label" "Compose scroll: janky frames, %" "$(jank_field janky_pct "$line")"
  bench_sample "$label" "Compose scroll: frame time p50, ms" "$(jank_field p50 "$line")"
  bench_sample "$label" "Compose scroll: frame time p90, ms" "$(jank_field p90 "$line")"
  bench_sample "$label" "Compose scroll: frame time p99, ms" "$(jank_field p99 "$line")"
  bench_sample "$label" "Compose scroll: frames rendered" "$(jank_field frames "$line")"
}
# tap_frames ARM LABEL AVD: --taps taps through `simee serve`, each to the first frame that shows it. The spot
# is input-latency.sh's (700, 1500 of 1080x2400), scaled to this screen: the launcher's empty workspace.
tap_frames() {
  local arm=$1 label=$2 avd=$3 w h out=""
  w=${lcd%%x*}
  h=${lcd#*x}
  h=${h%%@*}
  "$BENCH_ADB" -s "emulator-$port" shell 'settings put system pointer_location 1; settings put system screen_off_timeout 1800000; svc power stayon true; input keyevent KEYCODE_HOME' >/dev/null
  sleep 3
  rm -f "$SOCK_DIR/a.sock"
  serve_start "$BENCH_SIMEE" "$SOCK_DIR/a.sock"
  out=$(BENCH_CALL_TIMEOUT=300 with_timeout "$BENCH_REPO/target/release/examples/input_latency" --socket "$SOCK_DIR/a.sock" --device "$avd" \
    --avd-dir "$BENCH_AVD_HOME/$avd.avd" --x $((w * 700 / 1080)) --y $((h * 1500 / 2400)) --taps "$taps" 2>"$BENCH_WORK/taps.log" |
    python3 -I -c '
import json, sys
s = json.load(sys.stdin)
t = next(x for x in s["stages"] if x["stage"] == "tap -> first changed frame seen")
print(*("failed" if t[k] is None else "%.1f" % t[k] for k in ("median_ms", "p90_ms")), s["missed"])' 2>>"$BENCH_WORK/taps.log") ||
    bench_log "round $BENCH_ROUND $arm: the taps failed: $(tail -1 "$BENCH_WORK/taps.log")"
  read -r w h out <<<"$out"
  bench_sample "$label" "tap to the first changed frame: median, ms" "${w:-failed}"
  bench_sample "$label" "tap to the first changed frame: p90, ms" "${h:-failed}"
  [ -z "$out" ] || bench_sample "$label" "taps with no changed frame" "$out"
  bench_stop_pid "$SERVE_PID" 5
  "$BENCH_ADB" -s "emulator-$port" shell settings put system pointer_location 0 >/dev/null
}
# guest_s CMD: the seconds CMD took in the guest, by the guest's clock (adb's own time isn't in it); status 1
# when the guest didn't say or CMD failed.
guest_s() {
  BENCH_CALL_TIMEOUT=180 with_timeout "$BENCH_ADB" -s "emulator-$port" shell "a=\$(date +%s%N); $1 >/dev/null 2>&1 && echo \$a \$(date +%s%N)" |
    awk 'NF == 2 { printf "%.4f\n", ($2 - $1) / 1e9; ok = 1 } END { exit !ok }'
}
# mib_s MIB CMD...: MIB over the seconds CMD prints.
mib_s() {
  local mib=$1 s
  shift
  s=$("$@") && awk -v m="$mib" -v s="$s" 'BEGIN { if (s <= 0) exit 1; printf "%.1f\n", m / s }'
}
# net_s to|from MIB: the seconds MIB took to (or from) the guest through the emulator's own network, timed by
# the server on the host's loopback from its first byte to the last.
net_s() {
  local port_file="$BENCH_WORK/net-port" p server
  rm -f "$port_file"
  timeout -k 5 120 python3 -I "$BENCH_DIR/net-server.py" "$1" "$2" "$port_file" >"$BENCH_WORK/net-s" &
  server=$!
  for _ in $(seq 1 50); do
    [ ! -s "$port_file" ] || break
    sleep 0.1
  done
  p=$(<"$port_file")
  if [ "$1" = to ]; then
    # Its input stays open, so nc ends at the host's end of file, after the last byte.
    BENCH_CALL_TIMEOUT=120 with_timeout "$BENCH_ADB" -s "emulator-$port" shell "sleep 15 | nc 10.0.2.2 $p >/dev/null" >/dev/null 2>&1
  else
    BENCH_CALL_TIMEOUT=120 with_timeout "$BENCH_ADB" -s "emulator-$port" shell "dd if=/dev/zero bs=1048576 count=$2 2>/dev/null | nc 10.0.2.2 $p" >/dev/null 2>&1
  fi
  wait "$server" && cat "$BENCH_WORK/net-s"
}
# disk_net LABEL: the --io rows.
disk_net() {
  local label=$1 d=/data/local/tmp i v small adb=("$BENCH_ADB" -s "emulator-$port")
  local reads="" writes="" to="" from=""
  with_timeout "${adb[@]}" root >/dev/null 2>&1
  sleep 3
  with_timeout "${adb[@]}" wait-for-device
  if [ "$(with_timeout "${adb[@]}" shell id -u | tr -d '\r')" != 0 ]; then
    bench_log "round $BENCH_ROUND $label: no adb root: the disk reads would come from the guest's page cache"
    bench_sample "$label" "disk read, MiB/s" failed
    return 0
  fi
  BENCH_CALL_TIMEOUT=180 with_timeout "${adb[@]}" shell "dd if=/dev/urandom of=$d/src bs=1048576 count=256 2>/dev/null; sync"
  for i in 1 2 3; do
    with_timeout "${adb[@]}" shell 'echo 3 >/proc/sys/vm/drop_caches'
    v=$(mib_s 256 guest_s "cat $d/src") && reads+="$v"$'\n'
    v=$(mib_s 256 guest_s "dd if=$d/src of=$d/dst bs=1048576 conv=fsync") && writes+="$v"$'\n'
    with_timeout "${adb[@]}" shell "rm -f $d/dst; sync"
  done
  small=$(guest_s "for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do dd if=$d/src of=$d/small bs=4096 count=1 conv=fsync || exit 1; done")
  with_timeout "${adb[@]}" shell "rm -f $d/src $d/small"
  net_s to 50 >/dev/null
  net_s from 50 >/dev/null
  for i in 1 2 3; do
    v=$(mib_s 200 net_s to 200) && to+="$v"$'\n'
    v=$(mib_s 200 net_s from 200) && from+="$v"$'\n'
  done
  rate() {
    v=$(median <<<"$2")
    bench_sample "$label" "$1, MiB/s" "${v:-failed}"
  }
  rate "disk read" "$reads"
  rate "disk write with fsync" "$writes"
  bench_sample "$label" "4 KiB write and fsync, ms" "$(awk -v s="$small" 'BEGIN { if (s == "") print "failed"; else printf "%.2f", s * 1000 / 20 }')"
  rate "network to the guest" "$to"
  rate "network from the guest" "$from"
}
# boot_all ARM PHASE AVD...: launches every AVD at once and waits until all have booted; records the times.
# Fills many_pids. Returns 1 when one didn't boot.
boot_all() {
  local arm=$1 phase=$2 label t0 n i up=0 times="" done_at=() avds avd deadline
  shift 2
  avds=("$@")
  n=${#avds[@]}
  label=$(label_of "$arm")
  arm_how "$arm" "$phase"
  many_pids=()
  t0=$(now)
  for ((i = 0; i < n; i++)); do
    android_launch "$arm_boot" "${avds[i]}" $((port + 2 * i)) "$BENCH_WORK/$phase-$BENCH_ROUND-$arm-$i.log" "${arm_args[@]}"
    many_pids+=("$BOOT_PID")
    done_at+=("")
  done
  deadline=$((SECONDS + ${BOOT_TIMEOUT:-300}))
  while [ "$up" -lt "$n" ] && [ "$SECONDS" -lt "$deadline" ]; do
    for ((i = 0; i < n; i++)); do
      [ -z "${done_at[i]}" ] || continue
      # A device under this load can leave a call unanswered: don't let one hold up the others.
      if [ "$(BENCH_CALL_TIMEOUT=10 with_timeout "$BENCH_ADB" -s "emulator-$((port + 2 * i))" shell getprop sys.boot_completed 2>/dev/null | tr -d '\r')" = 1 ]; then
        done_at[i]=$(since "$t0")
        times+="${done_at[i]}"$'\n'
        up=$((up + 1))
      fi
    done
    sleep 0.25
  done
  bench_log "round $BENCH_ROUND $arm $phase: $up of $n booted at ${times//$'\n'/ }s"
  for ((i = 0; i < n; i++)); do
    [ -n "${done_at[i]}" ] || keep_failed_boot "$phase-$BENCH_ROUND-$arm-$i" "$arm" "${avds[i]}" $((port + 2 * i)) "${many_pids[i]}" "$BENCH_WORK/$phase-$BENCH_ROUND-$arm-$i.log"
  done
  if ! is_stock "$arm"; then
    for ((i = 0; i < n; i++)); do
      avd=$(emu_not_simees_renderer "$BENCH_WORK/$phase-$BENCH_ROUND-$arm-$i.log") && bench_die "$arm didn't run simee's renderer: $avd"
    done
  fi
  bench_sample "$label" "$n devices, $phase boot: devices that didn't boot" $((n - up))
  if [ "$up" -lt "$n" ]; then
    bench_sample "$label" "$n devices, $phase boot: launch until all booted, s" failed
    return 1
  fi
  bench_sample "$label" "$n devices, $phase boot: launch until all booted, s" "$(sort -n <<<"${times%$'\n'}" | tail -1)"
  bench_sample "$label" "$n devices, $phase boot: launch until the median device booted, s" "$(median <<<"$times")"
}
stop_all() {
  local i
  for ((i = 0; i < ${#many_pids[@]}; i++)); do android_stop "${many_pids[i]}" $((port + 2 * i)); done
}
# measure_many ARM: one round of one arm with --devices devices.
measure_many() {
  local arm=$1 label i avds=() c0 c1 u0 u1 e0 e1 n=$devices
  label=$(label_of "$arm")
  for ((i = 0; i < n; i++)); do
    avds+=("bench-kvm-$$-$BENCH_ROUND-$arm-$i")
    avd_create "${avds[i]}" "$IMAGE_DIR" -cores "$cores" -memory "$ram" -lcd "$lcd"
  done
  boot_all "$arm" cold "${avds[@]}"
  stop_all
  if boot_all "$arm" warm "${avds[@]}"; then
    sleep "$settle"
    bench_sample "$label" "$n devices, memory: RSS of all, MB" "$(rss_mb "${many_pids[@]}")"
    bench_sample "$label" "$n devices, memory: PSS of all, MB" "$(pss_mb "${many_pids[@]}")"
    # PSS leaves out what was swapped: say when that isn't nothing.
    bench_log "round $BENCH_ROUND $arm: $(awk '/^MemAvailable/ { a = $2 } /^SwapTotal/ { t = $2 } /^SwapFree/ { f = $2 } END { printf "host memory available %d MB, swap used %d MB", a / 1024, (t - f) / 1024 }' /proc/meminfo)"
    c0=$(cpu_s "${many_pids[@]}")
    e0=$(kvm_exits)
    u0=$(cut -d' ' -f1 /proc/uptime)
    sleep "$window"
    c1=$(cpu_s "${many_pids[@]}")
    e1=$(kvm_exits)
    u1=$(cut -d' ' -f1 /proc/uptime)
    exit_rates "$label" "idle, $n devices" "$e0" "$e1" "$(awk -v a="$u0" -v b="$u1" 'BEGIN { print b - a }')"
    bench_sample "$label" "$n devices, idle host CPU over ${window} s, % of one core" \
      "$(awk -v a="$c0" -v b="$c1" -v t0="$u0" -v t1="$u1" 'BEGIN { printf "%.1f", (b - a) * 100 / (t1 - t0) }')"
  fi
  stop_all
  for ((i = 0; i < n; i++)); do avd_delete "${avds[i]}"; done
}
# measure ARM: one round of one arm, on a new AVD of its own that is deleted at the end.
measure() {
  local arm=$1 label avd kind n c0 c1 u0 u1 e0 e1 jank_line
  label=$(label_of "$arm")
  avd="bench-kvm-$$-$BENCH_ROUND-$arm"
  avd_create "$avd" "$IMAGE_DIR" -cores "$cores" -memory "$ram" -lcd "$lcd"
  if boot "$arm" "$avd" cold; then android_stop "$BOOT_PID" "$port"; fi
  if ! boot "$arm" "$avd" warm; then
    avd_delete "$avd"
    return 0
  fi
  note_renderer "$arm" "$BENCH_WORK/warm-$BENCH_ROUND-$arm.log"
  bench_log "round $BENCH_ROUND $arm: settling ${settle} s"
  sleep "$settle"
  bench_sample "$label" "memory: RSS of the process tree, MB" "$(rss_mb "$BOOT_PID")"
  bench_sample "$label" "memory: PSS of the process tree, MB" "$(pss_mb "$BOOT_PID")"
  # Idle host CPU: CPU seconds of the tree over the window, as % of one core (wall time from /proc/uptime).
  c0=$(cpu_s "$BOOT_PID")
  e0=$(kvm_exits)
  u0=$(cut -d' ' -f1 /proc/uptime)
  sleep "$window"
  c1=$(cpu_s "$BOOT_PID")
  e1=$(kvm_exits)
  u1=$(cut -d' ' -f1 /proc/uptime)
  exit_rates "$label" idle "$e0" "$e1" "$(awk -v a="$u0" -v b="$u1" 'BEGIN { print b - a }')"
  bench_sample "$label" "idle host CPU over ${window} s, % of one core" \
    "$(awk -v a="$c0" -v b="$c1" -v t0="$u0" -v t1="$u1" 'BEGIN { printf "%.1f", (b - a) * 100 / (t1 - t0) }')"
  # `simee screenshot` reads emu's display socket, so it is measured on emu's arms only; adb on every arm.
  : >"$BENCH_WORK/shots-simee.txt"
  if ! is_stock "$arm"; then
    # A first call warms the path (the server's first frame); it isn't counted.
    with_timeout "$BENCH_SIMEE" screenshot "$avd" "$BENCH_WORK/shot.png" >/dev/null 2>&1
    time_calls "$shots" "$BENCH_SIMEE" screenshot "$avd" "$BENCH_WORK/shot.png" >"$BENCH_WORK/shots-simee.txt"
  fi
  time_calls "$shots" "$BENCH_ADB" -s "emulator-$port" exec-out screencap -p >"$BENCH_WORK/shots-adb.txt"
  for kind in simee adb; do
    [ "$kind" = simee ] && is_stock "$arm" && continue
    n=$(wc -l <"$BENCH_WORK/shots-$kind.txt")
    if [ "$n" -gt 0 ]; then
      bench_sample "$label" "screenshot via $kind: p50, ms" "$(pct 50 <"$BENCH_WORK/shots-$kind.txt")"
      bench_sample "$label" "screenshot via $kind: p95, ms" "$(pct 95 <"$BENCH_WORK/shots-$kind.txt")"
    else
      bench_sample "$label" "screenshot via $kind: p50, ms" failed
    fi
  done
  if [ "$BENCH_ROUND" -le "$jank" ]; then
    jank_line=$(BENCH_CALL_TIMEOUT=${BENCH_JANK_TIMEOUT:-300} bench_jank "$BENCH_WORK/jank.log" "emulator-$port" "$BOOT_PID") || bench_log "round $BENCH_ROUND $arm: android-jank.sh failed or timed out: $(tail -1 "$BENCH_WORK/jank.log" 2>/dev/null)"
    bench_log "round $BENCH_ROUND $arm jank: $jank_line"
    bench_sample "$label" "janky frames, %" "$(jank_field janky_pct "$jank_line")"
    bench_sample "$label" "frame time p50, ms" "$(jank_field p50 "$jank_line")"
    bench_sample "$label" "frame time p90, ms" "$(jank_field p90 "$jank_line")"
    bench_sample "$label" "frame time p99, ms" "$(jank_field p99 "$jank_line")"
    bench_sample "$label" "frames rendered" "$(jank_field frames "$jank_line")"
    [ -z "$scroll_apk" ] || scroll "$arm" "$label"
  fi
  [ "$taps" = 0 ] || is_stock "$arm" || tap_frames "$arm" "$label" "$avd"
  [ "$io" = 0 ] || disk_net "$label"
  android_stop "$BOOT_PID" "$port"
  avd_delete "$avd"
}

# write_result [NOTE]: the result of the rounds finished so far, written (JSON, host record, summary
# table) after every round and again at the end, to one file. Prints the table.
write_result() {
  local columns="" arm pacing config table result
  for arm in "${arm_list[@]}"; do columns="${columns:+$columns,}$(label_of "$arm")"; done
  if [ "$jank" -ge "$BENCH_ROUNDS" ]; then pacing="every round"; elif [ "$jank" = 0 ]; then pacing="no round"; else pacing="rounds 1 to $jank"; fi
  [ "$devices" = 1 ] || pacing="no round, $devices devices at once"
  config="$IMAGE_DIR (AVD created ${AVD_MODE:-fresh}), $lcd, $cores vCPUs, $ram MB${gpu:+, -gpu $gpu}"
  # Not in a command substitution: that subshell would lose BENCH_RESULT, which names the file.
  bench_checkpoint "$columns" "GitHub runner, Linux with KVM (-accel on); image $config; ${settle} s settle, ${window} s idle window, ${shots} screenshots per round, frame pacing in $pacing. Not comparable with a quiet-host row.${1:+ $1}" >"$BENCH_WORK/table.txt"
  table=$(<"$BENCH_WORK/table.txt")
  result=$BENCH_RESULT
  python3 -I - "$result" "$profile" <<'EOF'
import json, os, sys
r = json.load(open(sys.argv[1]))
r['runner'] = json.load(open(sys.argv[2]))
tmp = sys.argv[1] + '.tmp'
json.dump(r, open(tmp, 'w'), indent=1)
os.replace(tmp, sys.argv[1])
EOF
  {
    echo "### Linux with KVM (GitHub runner)"
    echo
    printf '%s\n' "$table"
  } >"$BENCH_OUT/linux-kvm-summary.md"
  printf '%s\n' "$table"
}

# The rounds. With --budget, a round starts only when the longest round so far still fits.
started=$SECONDS
longest=0
done_rounds=0
stopped=""
for BENCH_ROUND in $(seq 1 "$BENCH_ROUNDS"); do
  if ! bench_budget_allows "$budget" $((SECONDS - started)) "$longest" "$done_rounds"; then
    stopped="Stopped after $done_rounds of $BENCH_ROUNDS rounds: the ${budget} min budget leaves no room for another (the longest round took $((longest / 60)) min $((longest % 60)) s)."
    bench_log "$stopped"
    break
  fi
  round_start=$SECONDS
  # Each round starts one arm later, so over as many rounds as arms each has every place once.
  order=()
  for ((i = 0; i < ${#arm_list[@]}; i++)); do order+=("${arm_list[(i + BENCH_ROUND - 1) % ${#arm_list[@]}]}"); done
  for arm in "${order[@]}"; do
    if [ "$devices" = 1 ]; then measure "$arm"; else measure_many "$arm"; fi
  done
  done_rounds=$BENCH_ROUND
  [ $((SECONDS - round_start)) -le "$longest" ] || longest=$((SECONDS - round_start))
  # A partial result, in case the job is cancelled or times out before the next round ends.
  if [ "$BENCH_ROUND" -lt "$BENCH_ROUNDS" ]; then
    write_result "PARTIAL: $BENCH_ROUND of $BENCH_ROUNDS rounds finished when this was written." >/dev/null
  fi
done

write_result "$stopped"
bench_log "result: $BENCH_RESULT"

# A run that measured nothing must not look green: every arm needs a number from at least one
# round (a failed or empty cell is not one) for every metric it measures, and some boot must have
# succeeded.
missing=()
for arm in "${arm_list[@]}"; do
  label=$(label_of "$arm")
  metrics=("cold boot: launch until sys.boot_completed, s" "warm boot: launch until sys.boot_completed, s"
    "memory: RSS of the process tree, MB" "memory: PSS of the process tree, MB"
    "idle host CPU over ${window} s, % of one core" "screenshot via adb: p50, ms")
  is_stock "$arm" || metrics+=("screenshot via simee: p50, ms")
  [ "$jank" -gt 0 ] && metrics+=("frame time p50, ms")
  [ "$jank" -gt 0 ] && [ -n "$scroll_apk" ] && metrics+=("Compose scroll: frame time p50, ms")
  [ "$taps" -gt 0 ] && ! is_stock "$arm" && metrics+=("tap to the first changed frame: median, ms")
  [ "$io" = 1 ] && metrics+=("disk read, MiB/s" "network to the guest, MiB/s")
  [ "$devices" = 1 ] || metrics=("$devices devices, cold boot: launch until all booted, s" "$devices devices, warm boot: launch until all booted, s"
    "$devices devices, memory: PSS of all, MB" "$devices devices, idle host CPU over ${window} s, % of one core")
  for metric in "${metrics[@]}"; do
    awk -F'\t' -v a="$label" -v m="$metric" '$2 == a && $3 == m && $4 ~ /^-?[0-9.]+$/ { ok = 1 } END { exit !ok }' "$BENCH_SAMPLES" ||
      missing+=("$metric ($label)")
  done
done
if [ ${#missing[@]} -gt 0 ]; then
  printf 'linux-kvm.sh: no sample in any round for: %s\n' "${missing[@]}" >&2
  exit 1
fi
