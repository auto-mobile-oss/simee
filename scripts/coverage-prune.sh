#!/usr/bin/env bash
# Drops the .profraw files llvm-profdata can't read before `cargo llvm-cov report` merges them
# (#758). A test that kills an instrumented child while the child's profile runtime writes at exit
# leaves a truncated profile, and one unreadable file makes the whole merge fail after every test
# passed. Each dropped file is named, with its size, the time it was last written (UTC) and its first
# 16 bytes. CI writes merge pools (`simee-%8m`, #3426), so its name holds the binary signature and
# pool slot, not a PID (cargo-llvm-cov's default name holds the PID); the time is what finds the
# test behind it: the job log stamps every test's PASS line, and the test that ran then is the one
# whose child was killed. The count goes to the job summary as a warning. The
# coverage floor is unchanged: dropping every profile fails the report.
#
#   scripts/coverage-prune.sh <profraw dir> [llvm-profdata]
#
# llvm-profdata defaults to the toolchain's (the llvm-tools component cargo-llvm-cov uses).
set -euo pipefail
# shellcheck source=cores.sh
. "$(dirname "$0")/cores.sh"

dir=${1:?usage: coverage-prune.sh <profraw dir> [llvm-profdata]}
if [ $# -ge 2 ]; then
  profdata=$2
else
  host=$(rustc -vV | sed -n 's/^host: //p')
  profdata="$(rustc --print sysroot)/lib/rustlib/$host/bin/llvm-profdata"
fi
if [ ! -x "$profdata" ]; then
  echo "coverage-prune: no llvm-profdata at $profdata (rustup component add llvm-tools)" >&2
  exit 2
fi
if [ ! -d "$dir" ]; then
  echo "coverage-prune: no profile directory $dir" >&2
  exit 2
fi

# `llvm-profdata show` reads one file per call, and a workspace run with one file per process
# leaves thousands (7423 on 2026-12-08, 107-129 s one at a time on a 4-CPU runner; CI's merge
# pools leave far fewer): check them in parallel, a batch per call
# of `sh`, one job per CPU or granted core (scripts/cores.sh; COVERAGE_PRUNE_JOBS overrides). Only the unreadable ones come back,
# and they are named and dropped one at a time below, in name order.
jobs=${COVERAGE_PRUNE_JOBS:-$(cores)}
total=$(find "$dir" -maxdepth 1 -name '*.profraw' -type f | wc -l | tr -d ' ')
# The inner script's $1 and $f are its own, expanded by `sh`, not here.
# shellcheck disable=SC2016
bad=$(find "$dir" -maxdepth 1 -name '*.profraw' -type f -print0 |
  xargs -0 -n 64 -P "$jobs" sh -c 'p=$1; shift; for f; do "$p" show "$f" >/dev/null 2>&1 || printf "%s\n" "$f"; done' sh "$profdata" |
  LC_ALL=C sort)
dropped=0
while IFS= read -r f; do
  [ -n "$f" ] || continue
  mtime=$(date -u -r "$f" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)
  head16=$(head -c 16 -- "$f" | od -An -tx1 | tr -s ' \n' ' ' | sed 's/^ //; s/ $//')
  echo "coverage-prune: dropping unreadable profile $f ($(wc -c <"$f" | tr -d ' ') bytes, written $mtime, starts ${head16:-empty})"
  rm -f -- "$f"
  dropped=$((dropped + 1))
done <<<"$bad"
echo "coverage-prune: kept $((total - dropped)) of $total profile(s)"
if [ "$dropped" -gt 0 ]; then
  note="dropped $dropped unreadable .profraw file(s) of $total before merging coverage (#758)"
  echo "::warning::$note"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    echo "Coverage: $note" >>"$GITHUB_STEP_SUMMARY"
  fi
fi
