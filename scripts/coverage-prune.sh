#!/usr/bin/env bash
# Drops the .profraw files llvm-profdata can't read before `cargo llvm-cov report` merges them
# (#758). A test that kills an instrumented child while the child's profile runtime writes at exit
# leaves a truncated profile, and one unreadable file makes the whole merge fail after every test
# passed. Each dropped file is named, with its size, the time it was last written (UTC) and its first
# 16 bytes. Its name holds only the PID and binary signature of the process that wrote it, so the
# time is what finds the test behind it: the job log stamps every test's PASS line, and the test that
# ran then is the one whose child was killed. The count goes to the job summary as a warning. The
# coverage floor is unchanged: dropping every profile fails the report.
#
#   scripts/coverage-prune.sh <profraw dir> [llvm-profdata]
#
# llvm-profdata defaults to the toolchain's (the llvm-tools component cargo-llvm-cov uses).
set -euo pipefail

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

total=0
dropped=0
for f in "$dir"/*.profraw; do
  [ -e "$f" ] || continue
  total=$((total + 1))
  if ! "$profdata" show "$f" >/dev/null 2>&1; then
    mtime=$(date -u -r "$f" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)
    head16=$(head -c 16 -- "$f" | od -An -tx1 | tr -s ' \n' ' ' | sed 's/^ //; s/ $//')
    echo "coverage-prune: dropping unreadable profile $f ($(wc -c <"$f" | tr -d ' ') bytes, written $mtime, starts ${head16:-empty})"
    rm -f -- "$f"
    dropped=$((dropped + 1))
  fi
done
echo "coverage-prune: kept $((total - dropped)) of $total profile(s)"
if [ "$dropped" -gt 0 ]; then
  note="dropped $dropped unreadable .profraw file(s) of $total before merging coverage (#758)"
  echo "::warning::$note"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    echo "Coverage: $note" >>"$GITHUB_STEP_SUMMARY"
  fi
fi
