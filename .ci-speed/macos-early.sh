#!/usr/bin/env bash
# Is the first build of a macOS job slower than the same build minutes later? The `lint-test`
# main test build three times over main's restored cache, with what else is using the CPUs.
set -euo pipefail
source .ci-speed/lib.sh
packages=()
while read -r name; do
  [[ $name == simee-whep-tests ]] || packages+=(-p "$name")
done < <(sed -e 's/#.*//' -e 's/[[:space:]]//g' -e '/^$/d' .config/macos-tests.txt)
MAIN=(cargo nextest run --locked --cargo-profile ci --hide-progress-bar "${packages[@]}" --no-run --timings)
snap() { (sleep 20; top -l 2 -n 14 -o cpu -stats command,cpu,time 2> /dev/null | tail -16 > "$OUT/top-$1.txt") & }
uptime | tee "$OUT/uptime-start.txt"
for n in 1 2 3; do
  snap "$n"
  t "build-main-$n" "${MAIN[@]}"
  wait
  touch_workspace
done
sysctl -n hw.ncpu machdep.cpu.brand_string | tee "$OUT/cpu.txt"
summary
{ echo; echo '```text'; for f in "$OUT"/top-*.txt; do echo "== $f"; cat "$f"; done; echo '```'; } >> "$GITHUB_STEP_SUMMARY"
