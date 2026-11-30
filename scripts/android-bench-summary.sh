#!/usr/bin/env bash
# Summarize android-bench.sh results and flag the starved ones.
#
#   scripts/android-bench-summary.sh [result files...]    (default: bench/*.result)
#
# A host that is short of CPU keeps the guest's vCPU threads from running, so the emulator boots
# with far fewer vCPU0 guest entries than its siblings, even when the 1-minute load at launch and
# at boot looked fine (android-bench.sh's `load_starved`). This compares each run's `vcpu0_runs`
# with the median of the other runs of the same kind (emu or stock), boot type (`boot=`: first or
# warm, from BENCH_BOOT) and group (`group=`, from BENCH_GROUP, default the AVD name), since a
# first boot and a warm boot, or two images, differ several-fold on their own. A run is `starved`
# when it is below VCPU0_FRACTION of that median (default 0.5). Each run is judged against the
# others only, so a starved run doesn't pull the reference down. A run is `n/a` when it has no
# vcpu0_runs (stock), no boot type (a result from before the field), or no sibling in its group.
# Keep flagged runs out of medians.
#
# One line per run: label, vcpu0_runs, median of the others, ratio and the verdict (ok, starved
# or n/a), then a count line. Exit status 0 whatever the verdict; 2 for usage errors.
set -uo pipefail
frac=${VCPU0_FRACTION:-0.5}
awk -v f="$frac" 'BEGIN { exit !(f ~ /^[0-9]*\.?[0-9]+$/ && f + 0 > 0 && f + 0 <= 1) }' ||
  {
    echo "VCPU0_FRACTION must be a number in (0, 1], got '$frac'" >&2
    exit 2
  }
files=("$@")
if [ ${#files[@]} -eq 0 ]; then
  repo=$(cd "$(dirname "$0")/.." && pwd)
  files=("$repo"/bench/*.result)
fi
for f in "${files[@]}"; do
  [ -r "$f" ] || {
    echo "no such result file: $f" >&2
    exit 2
  }
done
cat "${files[@]}" | awk -v f="$frac" '
  function field(line, key) {
    if (match(" " line, " " key "=[^ ]*")) return substr(" " line, RSTART + 2 + length(key), RLENGTH - 2 - length(key))
    return ""
  }
  # median of every value in the group of run j except run j itself
  function median_others(j,   i, k, n, t, v) {
    for (i = 1; i <= total; i++) if (i != j && ok[i] && key[i] == key[j]) v[++n] = r[i] + 0
    if (n == 0) return ""
    for (i = 2; i <= n; i++) { t = v[i]; for (k = i - 1; k >= 1 && v[k] > t; k--) v[k + 1] = v[k]; v[k + 1] = t }
    return (n % 2) ? v[(n + 1) / 2] : (v[n / 2] + v[n / 2 + 1]) / 2
  }
  NF == 0 { next }
  { label[++total] = field($0, "label"); r[total] = field($0, "vcpu0_runs")
    grp = field($0, "group"); if (grp == "") grp = field($0, "avd")
    boot = field($0, "boot")
    key[total] = field($0, "kind") "|" boot "|" grp
    if (r[total] ~ /^[0-9]+$/ && boot != "") { ok[total] = 1; cnt++ } }
  END {
    flagged = 0
    for (j = 1; j <= total; j++) {
      m = ok[j] ? median_others(j) : ""
      if (m == "") { printf "%s vcpu0_runs=%s median_others= ratio= verdict=n/a\n", label[j], r[j]; continue }
      ratio = (m > 0) ? r[j] / m : 1
      verdict = (ratio < f) ? "starved" : "ok"
      if (verdict == "starved") flagged++
      printf "%s vcpu0_runs=%s median_others=%s ratio=%.2f verdict=%s\n", label[j], r[j], m, ratio, verdict
    }
    printf "runs=%d with_vcpu0=%d starved=%d fraction=%s\n", total, cnt, flagged, f
  }'
