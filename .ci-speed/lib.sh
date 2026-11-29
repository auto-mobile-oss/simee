#!/usr/bin/env bash
# Experiment helpers (temporary branch only): time a command, keep its log and cargo's timing report.
OUT=${OUT:-$PWD/.ci-speed/out}
mkdir -p "$OUT"

now() { perl -MTime::HiRes=time -e 'printf "%.3f\n", time'; }
# t <label> <command...>: wall-clock seconds to $OUT/times.tsv, output to $OUT/<label>.log, the
# newest cargo-timing.html written during the command to $OUT/<label>.html.
t() {
  local label=$1 start end rc marker
  shift
  marker=$(mktemp)
  echo "::group::$label: $*"
  start=$(now)
  set +e
  "$@" 2>&1 | tee "$OUT/$label.log"
  rc=${PIPESTATUS[0]}
  set -e
  end=$(now)
  echo "::endgroup::"
  awk -v l="$label" -v a="$start" -v b="$end" -v rc="$rc" 'BEGIN { printf "%s\t%.1f\t%s\n", l, b - a, rc }' | tee -a "$OUT/times.tsv"
  local html
  html=$(find "${TIMINGS_ROOTS[@]:-target}" -name 'cargo-timing-*.html' -newer "$marker" 2>/dev/null | head -1)
  [ -n "$html" ] && cp "$html" "$OUT/$label.html"
  rm -f "$marker"
  return 0
}

# Every workspace source looks changed to cargo, as after a fresh checkout over a restored
# dependency cache (rust-cache drops workspace members' artifacts): all members rebuild.
touch_workspace() {
  sleep 1
  find crates apps xtask \( -name '*.rs' -o -name '*.c' -o -name '*.m' -o -name '*.swift' \) -not -path '*/target/*' -exec touch {} +
}

summary() {
  local py
  py=$(command -v python3 || command -v python)
  "$py" -I .ci-speed/summarize.py "$OUT" | tee "$OUT/summary.md" >> "$GITHUB_STEP_SUMMARY"
}
