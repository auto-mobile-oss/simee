#!/usr/bin/env bash
# Scratch (#5227): the desktop's tests and scenes with Rune's precompiled shaders (0) and with ones compiled here (1).
set -uo pipefail
cargo test --locked --profile ci --no-run
cargo build --locked --profile ci
for off in "$@"; do
  if [[ $off == 1 ]]; then export RUNE_DISABLE_DXBC=1; else unset RUNE_DISABLE_DXBC; fi
  for i in 1 2 3; do
    s=$(date +%s%N)
    target/ci/simee-desktop.exe --snap "one$i.png" --scene demo >/dev/null 2>&1
    echo "COST off=$off one render $((($(date +%s%N) - s) / 1000000)) ms exit $?"
  done
  s=$(date +%s)
  SIMEE_REQUIRE_GPU=1 cargo test --locked --profile ci --no-fail-fast >"$RUNNER_TEMP/t$off.log" 2>&1
  echo "COST off=$off order=[$*] tests $(($(date +%s) - s))s exit $?"
  grep -E "^test result|FAILED|panicked|0xc0000005|Running " "$RUNNER_TEMP/t$off.log" | sed "s/^/  off=$off /"
  s=$(date +%s)
  pwsh ../scripts/ci/windows-scenes.ps1 -Bin target/ci/simee-desktop.exe -Out "scenes$off" >"$RUNNER_TEMP/s$off.log" 2>&1
  echo "COST off=$off scenes exit $? $(($(date +%s) - s))s"
  tail -4 "$RUNNER_TEMP/s$off.log"
done
exit 0
