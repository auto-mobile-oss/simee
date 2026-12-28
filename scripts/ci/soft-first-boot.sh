#!/usr/bin/env bash
# A first boot and a later one without KVM, for several emu builds in turn on one machine (#3273):
#   scripts/ci/soft-first-boot.sh <image directory> <output dir> <rounds> LABEL=EMU,MODE...
# EMU_X86_BOARD=qemu in the environment runs the guest in QEMU's TCG; without it, on simee's own CPU.
set -euo pipefail
image=$1 out=$2 rounds=$3
shift 3
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/soft-avd
mkdir -p "$ANDROID_AVD_HOME"
arms=("$@") pid=""
trap '[ -z "$pid" ] || kill -INT "$pid" 2>/dev/null || true' EXIT
boot() {
  local log=$out/$label-$r-$1.log t0=$SECONDS
  SIMEE_DISK_CACHE=$mode "$emu" -avd soft -port 5554 -no-window -no-audio -no-boot-anim -accel off -verbose >"$log" 2>&1 </dev/null &
  pid=$!
  took=failed
  while [ $((SECONDS - t0)) -lt 1200 ] && kill -0 "$pid" 2>/dev/null; do
    if grep -q '^emu: boot completed' "$log"; then
      took=$(sed -nE 's/^emu: boot completed in ([0-9.]+)s.*/\1/p' "$log" | head -1)
      break
    fi
    sleep 0.5
  done
  sleep 15
  t1=$(date +%s%N)
  kill -INT "$pid" 2>/dev/null || true
  wait "$pid" || true
  pid=""
  printf '%s\t%s\t%s\t%s\n' "$label" "$1" "$took" $((($(date +%s%N) - t1) / 1000000)) | tee -a "$out/soft.tsv"
}
for r in $(seq 1 "$rounds"); do
  for i in "${!arms[@]}"; do
    arm=${arms[$(((i + r) % ${#arms[@]}))]}
    label=${arm%%=*} rest=${arm#*=}
    emu=${rest%%,*} mode=${rest#*,}
    "$emu" -create-avd soft -sysdir "$image" -no-golden -cores 4 -memory 2048 -lcd 720x1280@320 >/dev/null
    sync
    boot first
    boot later
    "$emu" -delete-avd soft >/dev/null
  done
done
python3 -I - "$out/soft.tsv" <<'P' | tee "$out/soft.md"
import collections, statistics as s, sys
d = collections.defaultdict(list)
for l in open(sys.argv[1]):
    label, boot, took, stop = l.rstrip("\n").split("\t")
    d[boot, label].append((took, int(stop)))
print("| Boot | Build | s, each round | Median | Stop, s: median |\n|---|---|---|---|---|")
for (boot, label), v in sorted(d.items()):
    ok = [float(t) for t, _ in v if t != "failed"]
    print(f"| {boot} | {label} | {', '.join(t for t, _ in v)} | {s.median(ok) if ok else 'none'} | {s.median(x for _, x in v) / 1000:.1f} |")
P
