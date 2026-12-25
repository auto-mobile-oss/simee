#!/usr/bin/env bash
# Plants each mistake of a third of .github/x86-smc-plants, and says which of tests/coherence.rs find it: x86-smc.yml.
set -euo pipefail
lscpu | grep 'Model name'
table=$'| Mistake | vCPUs | Tests that fail |\n| --- | --- | --- |'
i=0
missed=0
for patch in .github/x86-smc-plants/*.patch; do
  name=$(basename "$patch" .patch)
  if [[ -n ${ONLY:-} && " $ONLY " != *" $name "* ]]; then continue; fi
  if (( i++ % 3 != SHARD )); then continue; fi
  git apply --check "$patch"
  git apply "$patch"
  cargo test --locked --release -p simee-emu-x86soft --test coherence --no-run
  # Those that one vCPU can show as well as several.
  case $name in
    ram-written-nothing) counts='1 4' ;;
    store-no-settle) counts='2 4' ;;
    *) counts=all ;;
  esac
  for cpus in $counts; do
    echo "::group::$name, $cpus"
    if [[ $cpus == all ]]; then unset SIMEE_X86_CPUS; else export SIMEE_X86_CPUS=$cpus; fi
    timeout 8m cargo test --locked --release --no-fail-fast -p simee-emu-x86soft --test coherence -- --test-threads=1 > log 2>&1 || true
    grep -E '^(test |thread|check|the guest)|^\S+: |panicked|hangs' log | cut -c1-300 || true
    echo '::endgroup::'
    tests=$(sed -n 's/^test \(\S*\) .*FAILED$/\1/p' log | sort -u | paste -sd' ' | sed 's/ /, /g')
    grep -q '^test result' log || tests="${tests:+$tests, }and the rest never ended"
    if [[ -z $tests ]]; then missed=1; fi
    table+=$'\n'"| $name | $cpus | ${tests:-**nothing**} |"
  done
  git apply -R "$patch"
done
echo "$table" | tee "$GITHUB_STEP_SUMMARY"
exit "$missed"
