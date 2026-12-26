#!/usr/bin/env bash
# Which x86 instructions an Android guest executes, counted (docs/research/x86-coverage.md, #4832).
#
#   scripts/bench/x86-coverage.sh --qemu QEMU --hotblocks SO --coverage BIN [--image DIR] [--model NAME]
#                                 [--port N] [--memory MB] [--static] [--emu BIN] [--out DIR]
#
# Boots a new AVD of --image (android-36 default x86_64) in QEMU's TCG (EMU_X86_BOARD=qemu, -accel off) twice: a first
# boot, ended at sys.boot_completed, and a second boot that is then used: the launcher, Settings and
# other apps, an app compiled ahead of time, checksums. QEMU runs as built from its release, with its own
# translation log (`-d in_asm`) and its own `hotblocks` plugin; --hotblocks is that plugin
# (contrib/plugins/libhotblocks.so in its build directory). QEMU needs Capstone, or the log has no
# instruction boundaries. The log goes through a pipe to --coverage (crates/emu-x86dec's
# x86_coverage example), which keeps counts and none of the guest's bytes.
#
# --model NAME replaces the guest's CPU model (`max`, every feature QEMU has), as `Nehalem`:
# x86-64-v2, no AVX. --static also counts the instructions in the image's kernel and libraries, and
# names the libraries with AVX code. Results: <out>/first-boot.tsv, use.tsv, static.tsv, facts.txt.
set -uo pipefail
export SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1
. "$(dirname "$0")/lib.sh"
image=system-images/android-36/default/x86_64
memory=3072
port=5760
model=max
qemu=""
hotblocks=""
coverage=""
static=0
while [ $# -gt 0 ]; do
  case $1 in
    --qemu | --hotblocks | --coverage | --image | --model | --port | --memory | --emu)
      [ $# -ge 2 ] || bench_die "$1 needs a value"
      case $1 in
        --qemu) qemu=$2 ;;
        --hotblocks) hotblocks=$2 ;;
        --coverage) coverage=$2 ;;
        --image) image=$2 ;;
        --model) model=$2 ;;
        --port) port=$2 ;;
        --memory) memory=$2 ;;
        --emu) BENCH_EMU=$2 ;;
        *) ;;
      esac
      shift 2
      ;;
    --static)
      static=1
      shift
      ;;
    *)
      bench_opt "$@"
      shift "$BENCH_SHIFT"
      ;;
  esac
done
for f in "$qemu" "$hotblocks" "$coverage"; do [ -f "$f" ] || bench_die "--qemu, --hotblocks and --coverage each need a file (got '$f')"; done
if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then bench_skip "emu runs QEMU on x86_64 Linux only"; fi
# Counts, not times: a busy host changes how long this takes and little else.
BENCH_QUIET_GATE=0
export BOOT_TIMEOUT=${BOOT_TIMEOUT:-7200}
android_env
image_dir "$image"
android_port "$port"
bench_start x86-coverage
emu_ready
sock_dir
serial="emulator-$port"
adb_shell() { timeout -k 5 1800 "$BENCH_ADB" -s "$serial" shell "$@" </dev/null; }

python3 -I "$BENCH_DIR/qemu_wrap.py" "$BENCH_WORK/qemu" "$SOCK_DIR/mon" \
  "$qemu;model=$model;accel=tb-size=2048;arg=-plugin;arg=$hotblocks,limit=0;arg=-d;arg=in_asm,plugin;arg=-D;arg=$SOCK_DIR/log" ||
  bench_die "the QEMU wrapper"
avd="bench-x86-$$"
avd_create "$avd" "$IMAGE_DIR" -cores 4 -memory "$memory" -lcd 720x1280@320

# boot NAME: starts the AVD with its log read into <out>/NAME.tsv.
boot() {
  rm -f "$SOCK_DIR/mon" "$SOCK_DIR/log"
  mkfifo "$SOCK_DIR/log"
  "$coverage" record <"$SOCK_DIR/log" >"$BENCH_OUT/$1.tsv" 2>"$BENCH_OUT/$1.record.log" &
  reader=$!
  android_boot "emu:EMU_X86_BOARD=qemu,EMU_QEMU=$BENCH_WORK/qemu" "$avd" "$port" "$BENCH_OUT/$1.log" -accel off || {
    kill "$reader" 2>/dev/null
    bench_die "$1: the guest didn't boot"
  }
  bench_log "$1: booted in ${BOOT_S}s"
}

# Ends the guest through QEMU's own `quit`, with no time limit: the plugin prints its table on the way out.
finish() {
  python3 -I -c '
import socket, sys
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.recv(4096)
s.sendall(b"quit\n")
try:
    while s.recv(4096):
        pass
except OSError:
    pass' "$SOCK_DIR/mon"
  wait "$reader" || bench_die "$1: the log reader failed: $(tail -3 "$BENCH_OUT/$1.record.log")"
  bench_stop_pid "$BOOT_PID"
  grep '^#' "$BENCH_OUT/$1.tsv" >&2
}

boot first-boot
finish first-boot

boot use
{
  echo "model $model"
  adb_shell getprop ro.build.fingerprint
  adb_shell getprop ro.zygote
  adb_shell getprop ro.product.cpu.abilist
  adb_shell 'getprop | grep dalvik.vm.isa'
  adb_shell uname -r
  adb_shell 'grep -m1 ^flags /proc/cpuinfo'
} >"$BENCH_OUT/facts.txt" 2>&1
# shellcheck disable=SC2016 # expanded in the guest
use() {
  adb_shell input keyevent KEYCODE_WAKEUP
  adb_shell wm dismiss-keyguard
  adb_shell input keyevent KEYCODE_HOME
  sleep 20
  adb_shell 'for i in 1 2 3 4; do input swipe 360 1000 360 400 250; sleep 1; input swipe 360 400 360 1000 250; sleep 1; done'
  # Every app with a launcher icon, each scrolled and typed into.
  adb_shell 'for a in $(cmd package query-activities --brief -a android.intent.action.MAIN -c android.intent.category.LAUNCHER | grep /); do
    echo "$a"; am start -W -n "$a"; sleep 5; input swipe 360 1000 360 400 250; sleep 1; input text hello; input keyevent KEYCODE_BACK; done'
  adb_shell am start -W -n com.android.settings/.Settings
  adb_shell 'for i in 1 2 3; do input swipe 360 1000 360 300 250; sleep 1; done'
  # The app compiler, a zip, and the C library's and BoringSSL's loops.
  adb_shell cmd package compile -m speed -f com.android.settings
  adb_shell 'cd /data/local/tmp && dd if=/dev/urandom of=r bs=1048576 count=8 && md5sum r && sha256sum r && sha512sum r && gzip -k r && rm -f r r.gz'
  adb_shell 'screencap -p /data/local/tmp/s.png; dumpsys >/dev/null; logcat -d | tail -1'
  adb_shell 'cmd media_session volume --show --set 5; svc wifi disable; svc wifi enable; sleep 10'
}
use >"$BENCH_OUT/use.steps.log" 2>&1
{
  echo "crashes in the crash log: $(adb_shell "logcat -d -b crash | grep -cE 'Fatal signal|FATAL EXCEPTION'")"
  adb_shell "logcat -d -b crash | grep -E 'Fatal signal|FATAL EXCEPTION|>>> ' | sort | uniq -c"
  echo "SIGILL: $(adb_shell "logcat -d | grep -c SIGILL")"
  adb_shell "dmesg | grep -iE 'invalid opcode|trap' | head"
} >>"$BENCH_OUT/facts.txt" 2>&1

finish use
if [ "$static" = 1 ]; then
  # The image's own files, read back from the guest: ART, bionic, the framework's libraries and boot
  # code. In a boot of its own, without the log, so that the reading isn't in the counts.
  files="$BENCH_WORK/files"
  mkdir -p "$files"
  android_boot "emu:EMU_X86_BOARD=qemu,EMU_QEMU=$qemu" "$avd" "$port" "$BENCH_OUT/files.log" -accel off || bench_die "files: the guest didn't boot"
  for dir in /system/lib64 /vendor/lib64 /system/framework/x86_64 \
    $(adb_shell 'ls -d /apex/*/lib64 /apex/*/javalib/x86_64 2>/dev/null' | tr -d '\r' | grep -v @); do
    mkdir -p "$files$(dirname "$dir")"
    timeout -k 5 1800 "$BENCH_ADB" -s "$serial" pull "$dir" "$files$dir" </dev/null 2>&1 | tail -1
  done >"$BENCH_OUT/files.steps.log"
  android_stop "$BOOT_PID" "$port"
  # The same library behind two paths (a link into an apex) counts once.
  find "$files" -type f -print0 | xargs -0 sha256sum | sort | awk 'seen[$1]++ { print substr($0, 67) }' | tr '\n' '\0' | xargs -0 rm -f
  # A bzImage's payload, by the offsets its setup header gives (Documentation: the x86 boot protocol).
  python3 -I - "$IMAGE_DIR/kernel-ranchu" "$files/vmlinux" <<'PY' || bench_log "no static count of the kernel"
import struct, subprocess, sys
d = open(sys.argv[1], "rb").read()
start = (d[0x1F1] + 1) * 512 + struct.unpack_from("<I", d, 0x248)[0]
payload = d[start:start + struct.unpack_from("<I", d, 0x24C)[0]]
tool = {b"\x1f\x8b": ["gzip", "-dc"], b"\x02\x21": ["lz4", "-dc"], b"\x28\xb5": ["zstd", "-dc"], b"\xfd7": ["xz", "-dc"]}[payload[:2]]
open(sys.argv[2], "wb").write(subprocess.run(tool, input=payload, stdout=subprocess.PIPE).stdout)
PY
  find "$files" -type f \( -name '*.so' -o -name '*.oat' -o -name vmlinux \) -print0 | sort -z |
    (cd "$files" && xargs -0 -s 1000000 "$coverage" static) | sed "s|$files/||" >"$BENCH_OUT/static.tsv"
  rm -rf "$files"
fi
bench_log "results in $BENCH_OUT"
