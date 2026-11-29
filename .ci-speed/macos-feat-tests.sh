#!/usr/bin/env bash
# macOS: do the feature-on tests take longer in one nextest run than in two? Built first, then
# only the tests are timed, each variant twice, alternating.
#   A  what lint-test ran: simee-mcp with tls, then simee-netshape and simee-api with inspect
#   B  one run with both features on
set -euo pipefail
source .ci-speed/lib.sh
NT=(cargo nextest run --locked --cargo-profile ci --hide-progress-bar)
TLS=(-p simee-mcp --features tls)
INSPECT=(-p simee-netshape -p simee-api --features simee-api/inspect)
BOTH=(-p simee-mcp -p simee-netshape -p simee-api --features simee-mcp/tls,simee-api/inspect)
uptime | tee "$OUT/uptime-start.txt"
t build-tls "${NT[@]}" "${TLS[@]}" --no-run
t build-inspect "${NT[@]}" "${INSPECT[@]}" --no-run
t build-both "${NT[@]}" "${BOTH[@]}" --no-run
for n in 1 2; do
  t "tests-tls-A$n" "${NT[@]}" "${TLS[@]}"
  t "tests-inspect-A$n" "${NT[@]}" "${INSPECT[@]}"
  t "tests-both-B$n" "${NT[@]}" "${BOTH[@]}"
done
summary
{
  echo
  echo '```text'
  for f in "$OUT"/tests-*.log; do
    printf '%s\t%s\n' "$(basename "$f" .log)" "$(sed 's/\x1b\[[0-9;]*m//g' "$f" | grep -E 'Summary \[' | tr -s ' ')"
  done
  echo '```'
} | tee "$OUT/tests-summary.txt" >> "$GITHUB_STEP_SUMMARY"
