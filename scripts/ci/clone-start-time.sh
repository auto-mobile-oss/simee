#!/usr/bin/env bash
# From nothing to a booted device made from a golden, and eight made at once, for several emu builds in turn (#3273):
#   scripts/ci/clone-start-time.sh <image directory> <output dir> <rounds> LABEL=EMU[,MODE]...
set -euo pipefail
image=$1 out=$2 rounds=$3
shift 3
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/clone-avd
mkdir -p "$ANDROID_AVD_HOME"
create() { "$1" -create-avd "$2" -sysdir "$image" -cores 4 -memory 2048 -lcd 720x1280@320 -require-golden; }
now() { echo $(($(date +%s%N) / 1000000)); }
first=${1#*=}
create "${first%,*}" first >"$out/golden.log"
"${first%,*}" -delete-avd first
arms=("$@")
for r in $(seq 1 "$rounds"); do
  for i in "${!arms[@]}"; do
    arm=${arms[$(((i + r) % ${#arms[@]}))]}
    label=${arm%%=*} emu=${arm#*=}
    mode=auto
    [[ $emu != *,* ]] || mode=${emu#*,}
    emu=${emu%,*}
    sync
    t0=$(now)
    create "$emu" timed >"$out/$label-$r-create.log" 2>&1
    t1=$(now)
    SIMEE_DISK_CACHE=$mode setsid "$emu" -avd timed -port 5554 -no-window -no-audio -no-boot-anim -accel on -verbose >"$out/$label-$r.log" 2>&1 </dev/null &
    pid=$!
    until grep -q '^emu: boot completed' "$out/$label-$r.log"; do
      kill -0 $pid
      sleep 0.02
    done
    t2=$(now)
    kill -INT $pid
    wait $pid || true
    # The next start of the same device.
    sync
    t3=$(now)
    SIMEE_DISK_CACHE=$mode setsid "$emu" -avd timed -port 5554 -no-window -no-audio -no-boot-anim -accel on -verbose >"$out/$label-$r-again.log" 2>&1 </dev/null &
    pid=$!
    until grep -q '^emu: boot completed' "$out/$label-$r-again.log"; do
      kill -0 $pid
      sleep 0.02
    done
    t4=$(now)
    kill -INT $pid
    wait $pid || true
    "$emu" -delete-avd timed >/dev/null 2>&1
    sync
    t5=$(now)
    making=()
    for n in 1 2 3 4 5 6 7 8; do
      create "$emu" "many$n" >"$out/$label-$r-many$n.log" 2>&1 &
      making+=($!)
    done
    for p in "${making[@]}"; do wait "$p"; done
    t6=$(now)
    for n in 1 2 3 4 5 6 7 8; do "$emu" -delete-avd "many$n" >/dev/null 2>&1; done
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$label" $((t1 - t0)) $((t2 - t1)) $((t2 - t0)) $((t4 - t3)) $((t6 - t5)) | tee -a "$out/start.tsv"
  done
done
python3 -I - "$out/start.tsv" <<'P' | tee "$out/start.md"
import statistics as s, sys
rows = [l.split("\t") for l in open(sys.argv[1])]
print("Seconds, median (range).\n")
print("| Build | Rounds | Made | First start to booted | Both | Second start to booted | Eight made at once |")
print("|---|---|---|---|---|---|---|")
for a in dict.fromkeys(r[0] for r in rows):
    v = [[int(x) / 1000 for x in r[1:]] for r in rows if r[0] == a]
    print(f"| {a} | {len(v)} | " + " | ".join(f"{s.median(c):.2f} ({min(c):.2f} to {max(c):.2f})" for c in zip(*v)) + " |")
P
