#!/usr/bin/env bash
# What a QEMU build does for software mode's guest, on a host with no KVM: boot time, idle host CPU,
# the host CPU of a guest that spawns processes (a few CR3 writes each), and the pipe ping-pong of
# docs/research/tcg-context-switch.md, on a small Linux guest that needs no Android image
# (docs/research/tcg-jump-cache.md says what it does and doesn't stand in for).
#
#   scripts/qemu/guest-bench.sh --kernel vmlinuz [--rounds 3] [--settle 30] [--window 40]
#                               [--no-quiet-gate] [--out DIR] NAME=QEMU_BIN...
#
# Each round boots every build once (the order rotates between rounds) with the QEMU command line
# emu's software mode uses (-accel tcg,thread=multi, -cpu max minus the host-dependent bits, 4 vCPUs,
# 1536 MiB), and prints one JSON line per boot: boot seconds (QEMU start to the guest's first
# message), idle and churn host CPU in cores (QEMU's utime+stime over --window s, after --settle s),
# and ping-pong round trips a second for two processes, two threads and one process, with and
# without a 128-page working set, and the passes and bad pages of mmstress (bad must be 0). Needs a host kernel image (--kernel; any x86_64 Linux bzImage that
# boots from an initramfs with a built-in serial console), gcc, busybox-static (an initramfs: a
# static busybox and docs/research/tcg-pingpong.c) and cpio. Waits for a quiet host first
# (scripts/bench/quiet.sh) unless --no-quiet-gate, and writes <out>/host.txt beside the results.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$(dirname "$here")")
kernel=
rounds=3
settle=30
window=40
gate=1
out=
builds=()
while [ $# -gt 0 ]; do
  case $1 in
    --kernel)
      kernel=$2
      shift 2
      ;;
    --rounds)
      rounds=$2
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
    --no-quiet-gate)
      gate=0
      shift
      ;;
    --out)
      out=$2
      shift 2
      ;;
    *=*)
      builds+=("$1")
      shift
      ;;
    *)
      echo "guest-bench: unknown argument $1" >&2
      exit 2
      ;;
  esac
done
[ -f "$kernel" ] || {
  echo "guest-bench: --kernel needs a kernel image" >&2
  exit 2
}
[ ${#builds[@]} -gt 0 ] || {
  echo "guest-bench: name at least one build: NAME=/path/to/qemu-system-x86_64" >&2
  exit 2
}
out=${out:-$(mktemp -d "${TMPDIR:-/tmp}/guest-bench.XXXXXX")}
mkdir -p "$out"

if [ "$gate" = 1 ]; then
  BENCH_QUIET_ALLOW_PIDS="$$" "$root/scripts/bench/quiet.sh" gate >&2 || {
    echo "guest-bench: the host is not quiet (--no-quiet-gate for a smoke run)" >&2
    exit 4
  }
fi
{
  uname -srm
  echo "cpus $(nproc)"
  grep -m1 'model name' /proc/cpuinfo
  grep MemTotal /proc/meminfo
  echo "load $(cut -d' ' -f1-3 /proc/loadavg)"
  echo "date $(date -u +%FT%TZ)"
  for b in "${builds[@]}"; do echo "build ${b%%=*} $("${b#*=}" --version | head -1)"; done
} >"$out/host.txt"

# The initramfs: static busybox, the ping-pong, and an init that prints markers the driver times.
rd=$out/initrd
mkdir -p "$rd/bin" "$rd/proc"
cp "$(command -v busybox)" "$rd/bin/busybox"
for c in sh mount sleep cat grep poweroff true; do ln -sf busybox "$rd/bin/$c"; done
gcc -O2 -static -o "$rd/bin/pingpong" "$root/docs/research/tcg-pingpong.c" -lpthread || exit 1
gcc -O2 -static -o "$rd/bin/mmstress" "$root/docs/research/tcg-mmstress.c" || exit 1
cat >"$rd/init" <<INIT
#!/bin/sh
mount -t proc proc /proc
echo SIMEE-BOOT \$(grep -c -w pcid /proc/cpuinfo) pcid-cpus
sleep $settle
echo SIMEE-IDLE-BEGIN
sleep $window
echo SIMEE-IDLE-END
echo SIMEE-CHURN-BEGIN
# Processes that start and end: a few CR3 writes each, about 100 a second.
end=\$((\$(cut -d. -f1 /proc/uptime) + $window))
while [ \$(cut -d. -f1 /proc/uptime) -lt \$end ]; do /bin/true; sleep 0.05; done
echo SIMEE-CHURN-END
for w in 0 128; do
  pingpong proc 20000 \$w
  pingpong thread 20000 \$w
  pingpong single 100000 \$w
done
# Address-space churn: any page that reads back wrong is a stale translation (bad must be 0).
mmstress 8 20
echo SIMEE-DONE
poweroff -f
INIT
chmod +x "$rd/init"
(cd "$rd" && find . | cpio -o -H newc --quiet | gzip) >"$out/initrd.gz" || exit 1

n=${#builds[@]}
for ((r = 0; r < rounds; r++)); do
  for ((i = 0; i < n; i++)); do
    b=${builds[$(((i + r) % n))]}
    python3 -I "$here/guest_bench.py" --name "${b%%=*}" --qemu "${b#*=}" --kernel "$kernel" --initrd "$out/initrd.gz" \
      --round "$r" --window "$window" | tee -a "$out/results.jsonl"
  done
done
echo "guest-bench: results in $out/results.jsonl" >&2
