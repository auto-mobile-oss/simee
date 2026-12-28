#!/usr/bin/env bash
# How long making a device from a golden takes, for several emu builds in turn on one machine (#3273):
#   scripts/ci/clone-time.sh <image directory> <output dir> <rounds> LABEL=EMU...
set -euo pipefail
image=$1 out=$2 rounds=$3
shift 3
mkdir -p "$out"
export ANDROID_AVD_HOME=${RUNNER_TEMP:?}/clone-avd
mkdir -p "$ANDROID_AVD_HOME"
create() { "$1" -create-avd "$2" -sysdir "$image" -cores 4 -memory 2048 -lcd 720x1280@320 -require-golden; }
create "${1#*=}" first | tee "$out/golden.log"
"${1#*=}" -delete-avd first
arms=("$@")
for r in $(seq 1 "$rounds"); do
  for i in "${!arms[@]}"; do
    arm=${arms[$(((i + r) % ${#arms[@]}))]}
    # Nothing left to write from the round before.
    sync
    t0=$(date +%s%N)
    create "${arm#*=}" timed >"$out/${arm%%=*}-$r.log" 2>&1
    t1=$(date +%s%N)
    grep -q 'started from the golden' "$out/${arm%%=*}-$r.log"
    sync
    t2=$(date +%s%N)
    "${arm#*=}" -delete-avd timed >/dev/null 2>&1
    printf '%s\t%s\t%s\n' "${arm%%=*}" $(((t1 - t0) / 1000000)) $(((t2 - t1) / 1000000)) | tee -a "$out/clone.tsv"
  done
done
{
  echo "| Build | Rounds | Made in, ms: median (range) | Left to write afterwards, ms: median |"
  echo "|---|---|---|---|"
  for arm in "${arms[@]}"; do
    awk -F'\t' -v a="${arm%%=*}" '$1 == a { print $2 "\t" $3 }' "$out/clone.tsv" | python3 -I -c '
import statistics as s, sys
v = [tuple(map(int, l.split())) for l in sys.stdin]
a = [x[0] for x in v]
print(f"| {sys.argv[1]} | {len(v)} | {s.median(a):.0f} ({min(a)} to {max(a)}) | {s.median(x[1] for x in v):.0f} |")' "${arm%%=*}"
  done
} | tee "$out/clone.md"
