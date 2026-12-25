#!/usr/bin/env bash
# How many of the `iretq` test's programs return, by seed, for the base and the changes; then the loads all over many pages, by turns.
set -euo pipefail
BASE=6ec10045a A=${A:?} B=${B:?}
git config user.name x && git config user.email x@example.com
for arm in base a b ab; do
  tree="$RUNNER_TEMP/$arm"
  case $arm in base | b) at=$BASE ;; a) at=$A ;; ab) at=$B ;; esac
  git worktree add -q --detach "$tree" "$at"
  if [ $arm = b ]; then git -C "$tree" cherry-pick "$B"; fi
  export CARGO_TARGET_DIR="$RUNNER_TEMP/t-$arm"
  echo "== $arm as it is"
  (cd "$tree" && cargo test --locked -p simee-emu-x86run --test generated 2>&1) | grep -aE "^test |returned|test result" | sed "s/^/ASIS $arm\t/" || true
  if [ $arm = a ] || [ $arm = b ]; then
    (cd "$tree" && { cargo test --locked --no-fail-fast -p simee-emu-x86run --test run --test tables --test vector --test chain 2>&1 || true; }
      cd "$tree" && cargo test --locked --no-fail-fast -p simee-emu-x86gen -p simee-emu-x86soft --all-targets 2>&1) |
      grep -aE "FAILED|^error|test result" | sed "s/^/ALONE $arm\t/" || true
  fi
  cp crates/emu-x86run/tests/speed.rs "$tree/crates/emu-x86run/tests/speed.rs"
  (cd "$tree" && cargo test --locked --release -p simee-emu-x86run --test speed --no-run)
  python3 - "$tree/crates/emu-x86run/tests/generated.rs" <<'P'
import sys
p=sys.argv[1]; s=open(p).read()
i=s.index("fn interrupt_returns_do_what_the_interpreter_does")
h,t=s[:i],s[i:]
def one(t,a,b):
    assert t.count(a)>=1,a
    return t.replace(a,b,1)
t=one(t,"Random(16)",'Random(std::env::var("SEED").unwrap().parse().unwrap())')
t=one(t,"returns > 15_000 && ","")
open(p,"w").write(h+t)
P
  for seed in 16 1016 2016 3016 4016 5016 6016 7016 8016; do
    (cd "$tree" && SEED=$seed cargo test --locked -q -p simee-emu-x86run --test generated interrupt_returns -- --nocapture 2>&1) |
      grep -aE "returned|FAILED|panicked" | cut -c1-240 | sed "s/^/RETURNS $arm $seed\t/" || true
  done
done
for round in $(seq 1 12); do
  for arm in base a b ab; do
    (cd "$RUNNER_TEMP/$arm" && CARGO_TARGET_DIR="$RUNNER_TEMP/t-$arm" cargo test --locked -q --release -p simee-emu-x86run --test speed -- --ignored --nocapture --test-threads=1 speed_of_the_second) |
      grep -aE "all over .*each" | sed "s/^/ROUND $round $arm\t/"
  done
done
