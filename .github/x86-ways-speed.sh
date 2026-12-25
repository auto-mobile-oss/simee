#!/usr/bin/env bash
# The base, each change alone and both, by turns, with the same measurements.
set -euo pipefail
BASE=6ec10045a A=${A:?} B=${B:?}
git config user.name x && git config user.email x@example.com
for arm in base a b ab; do
  tree="$RUNNER_TEMP/$arm"
  case $arm in base | b) at=$BASE ;; a) at=$A ;; ab) at=$B ;; esac
  git worktree add -q --detach "$tree" "$at"
  if [ $arm = b ]; then git -C "$tree" cherry-pick "$B"; fi
  cp crates/emu-x86run/tests/speed.rs "$tree/crates/emu-x86run/tests/speed.rs"
  (cd "$tree" && CARGO_TARGET_DIR="$RUNNER_TEMP/speed-$arm" cargo test --locked --release -p simee-emu-x86run --test speed --no-run)
done
sha256sum "$RUNNER_TEMP"/speed-*/release/deps/speed-*[0-9a-f]
for round in 1 2 3; do
  for arm in base a b ab; do
    (cd "$RUNNER_TEMP/$arm" && CARGO_TARGET_DIR="$RUNNER_TEMP/speed-$arm" cargo test --locked -q --release -p simee-emu-x86run --test speed -- --ignored --nocapture --test-threads=1 speed_of_the) |
      grep -aE "cycle|not in the cache" | sed "s/^/ROUND $round $arm\t/"
  done
done
