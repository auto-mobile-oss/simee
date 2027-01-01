#!/usr/bin/env bash
# Plants one fault in the arm64 translator and checks that the whole-machine comparison of
# crates/emu-a64diff finds it and shrinks it (#6235). A check that can't fail says nothing.
#
#   scripts/a64-plant.sh [faults|tables|rewrites|privilege|cores ...]   (default: all five)
#
# Each plant is a patch of emu-a64run in crates/emu-a64diff/plants/ (the fifth, `cores`, is a
# machine that drops what another vCPU broadcasts, `A64DIFF_PLANT=1`). The patch is applied, the
# group's test runs and must fail with a shrunk scenario, and the patch is reverted. Run on an arm64
# Linux or macOS host; the log of each is written to $OUT (default: target/a64-plants).
set -euo pipefail
cd "$(dirname "$0")/.."

out=${OUT:-target/a64-plants}
mkdir -p "$out"
groups=("$@")
[[ ${#groups[@]} -gt 0 ]] || groups=(faults tables rewrites privilege cores)
rounds=${A64DIFF_ROUNDS:-300}
status=0

for group in "${groups[@]}"; do
  patch=crates/emu-a64diff/plants/$group.patch
  log=$out/$group.log
  if [[ -f $patch ]]; then
    if ! git apply --check "$patch" 2>"$log"; then
      echo "$group: the patch no longer applies to emu-a64run; plant the fault by hand (see $patch)" | tee -a "$log"
      status=1
      continue
    fi
    git apply "$patch"
    trap 'git apply -R "$patch" 2> /dev/null || true' EXIT
  fi
  rc=0
  A64DIFF_PLANT=1 A64DIFF_ROUNDS=$rounds cargo test --release -p simee-emu-a64diff --test translator "machines_$group" -- --nocapture --test-threads=1 >"$log" 2>&1 || rc=$?
  if [[ -f $patch ]]; then
    git apply -R "$patch"
    trap - EXIT
  fi
  if [[ $rc -ne 0 ]] && grep -q '^shrunk:' "$log"; then
    echo "$group: found and shrunk ($(grep -c '^round ' "$log") scenarios reported, see $log); the first, shrunk:"
    awk '/^shrunk:/ { f = 1 } f { print "    " $0 } /^round / && f { exit }' "$log" | cut -c1-240 | head -40
  else
    echo "$group: NOT FOUND (exit $rc, see $log)"
    status=1
  fi
done
exit "$status"
