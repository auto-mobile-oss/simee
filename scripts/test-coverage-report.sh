#!/usr/bin/env bash
# Tests for scripts/ci/coverage-report.sh with a stub `cargo` and the real scripts/coverage-prune.sh
# over a stub llvm-profdata, no toolchain needed: a first report that passes never prunes; a failed
# one prunes and runs the report again, whose status is the step's; and a truncated profile still
# yields a report and a summary warning naming it.
#
#   scripts/test-coverage-report.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-coverage-report.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, condition result
  if [ "$2" = ok ]; then
    echo "ok   $1"
  else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

# The stub cargo's report fails while a profile it can't read is in $STUB_PROFILES (as the real
# merge does), or with STUB_UNDER_FLOOR set (coverage under the floor), and logs each call.
mkdir -p "$work/bin"
cat >"$work/bin/cargo" <<'EOF2'
#!/usr/bin/env bash
echo "cargo $*" >>"$STUB_LOG"
for f in "$STUB_PROFILES"/*.profraw; do
  [ -e "$f" ] || continue
  if [ "$(head -n 1 "$f")" != good ]; then
    echo "error: failed to merge data for report: invalid instrumentation profile data" >&2
    exit 1
  fi
done
echo "TOTAL 90.00%"
if [ -n "${STUB_UNDER_FLOOR:-}" ]; then
  echo "error: coverage under the floor" >&2
  exit 1
fi
EOF2
chmod +x "$work/bin/cargo"
cat >"$work/llvm-profdata" <<'EOF2'
#!/usr/bin/env bash
[ "$1" = show ] && [ "$(head -n 1 "$2")" = good ]
EOF2
chmod +x "$work/llvm-profdata"
# The prune script, run with the stub llvm-profdata, and a marker of each run.
cat >"$work/prune" <<EOF2
#!/usr/bin/env bash
echo prune >>"\$STUB_LOG"
exec "$here/coverage-prune.sh" "\$1" "$work/llvm-profdata"
EOF2
chmod +x "$work/prune"

run() { # profile dir; leaves $status, $summary, $log
  log="$work/log"
  summary="$work/summary.md"
  rm -f "$log" "$summary"
  : >"$log"
  PATH="$work/bin:$PATH" STUB_LOG="$log" STUB_PROFILES="$1" GITHUB_STEP_SUMMARY="$summary" \
    COVERAGE_PRUNE="$work/prune" "$here/ci/coverage-report.sh" "$1" >/dev/null 2>&1
  status=$?
}

clean="$work/clean"
mkdir -p "$clean"
echo good >"$clean/simee-1-1_0.profraw"
run "$clean"
check "a passing report succeeds" "$(is test "$status" -eq 0)"
check "a passing report never runs the prune" "$(is test "$(grep -c '^prune' "$log")" -eq 0)"
check "a passing report runs cargo llvm-cov report once with the floor" \
  "$(is test "$(grep -c '^cargo llvm-cov report --profile ci --summary-only --fail-under-lines 85$' "$log")" -eq 1)"
check "the summary has the report and no warning" \
  "$(is bash -c 'grep -q "TOTAL 90.00%" "$1" && ! grep -q "Coverage: the first report failed" "$1"' _ "$summary")"

trunc="$work/trunc"
mkdir -p "$trunc"
echo good >"$trunc/simee-2-1_0.profraw"
printf 'trunc' >"$trunc/simee-3-2_1.profraw"
run "$trunc"
check "a truncated profile still yields a passing report" "$(is test "$status" -eq 0)"
check "the failed report runs the prune once, then the report again" \
  "$(is test "$(grep -c . "$log")" -eq 3 -a "$(sed -n 2p "$log")" = prune -a "$(grep -c '^cargo' "$log")" -eq 2)"
check "the truncated profile is gone and the good one kept" \
  "$(is test ! -e "$trunc/simee-3-2_1.profraw" -a -e "$trunc/simee-2-1_0.profraw")"
check "the second report's table is in the summary" "$(is grep -q 'TOTAL 90.00%' "$summary")"
check "the summary warns and names the dropped file with its size and first bytes" \
  "$(is grep -Eq 'simee-3-2_1.profraw \(5 bytes, written .*starts 74 72 75 6e 63\)' "$summary")"
check "the summary says the first report failed" "$(is grep -q 'Coverage: the first report failed; 1 unreadable' "$summary")"

under="$work/under"
mkdir -p "$under"
echo good >"$under/simee-4-1_0.profraw"
STUB_UNDER_FLOOR=1 run "$under"
check "a run under the floor still fails with the second report's status" "$(is test "$status" -eq 1)"
check "that run neither pruned nor reported again: its profiles all merged (#3426)" "$(is test "$(grep -c '^cargo' "$log")" -eq 1 -a "$(grep -c '^prune' "$log")" -eq 0)"
check "that run's summary has the table and no dropped-file warning" \
  "$(is bash -c 'grep -q "TOTAL 90.00%" "$1" && ! grep -q "Coverage: the first report failed" "$1"' _ "$summary")"

# A truncated profile and a run under the floor at once: the merge fails first, the prune drops the
# file, and the second report's floor failure is still the step's status.
both="$work/both"
mkdir -p "$both"
echo good >"$both/simee-5-1_0.profraw"
printf 'trunc' >"$both/simee-6-2_1.profraw"
STUB_UNDER_FLOOR=1 run "$both"
check "a truncated profile under the floor prunes, reports again and fails" \
  "$(is test "$status" -eq 1 -a "$(grep -c '^cargo' "$log")" -eq 2 -a "$(grep -c '^prune' "$log")" -eq 1)"

if [ "$fails" -gt 0 ]; then
  echo "test-coverage-report: $fails failed"
  exit 1
fi
echo "test-coverage-report: all passed"
