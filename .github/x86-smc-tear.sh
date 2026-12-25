#!/usr/bin/env bash
# How many runs each model needs to find its planted mistake, over many seeds.
set -uo pipefail
scripts/tear.sh build
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-$PWD/tear/target}
[[ -d $CARGO_TARGET_DIR ]] || CARGO_TARGET_DIR=$PWD/target
for t in x86-blocks x86-first-translation x86-beside-code x86-grace x86-smp; do
  printf '%s:' "$t"
  for s in $(seq 1 "${SEEDS:-25}"); do
    tear test tear/Cargo.toml --no-build --test "$t" --plant-bug --runs 4000 --seed "$s" 2>&1 |
      perl -ne 'if (/^(?:PASS|FAIL) test \S+ .*? \d+\/(\d+) passed/) { print " $1"; exit }'
  done
  echo
done
