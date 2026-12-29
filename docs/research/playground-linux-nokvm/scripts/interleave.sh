#!/usr/bin/env bash
# interleave.sh <rounds>: baseline and optimized, one after the other, <rounds> times (order swapped each round).
here=$(cd "$(dirname "$0")" && pwd)
for r in $(seq 1 $1); do
  if [ $((r % 2)) = 1 ]; then order="baseline optimized"; else order="optimized baseline"; fi
  for a in $order; do
    if [ $a = optimized ]; then EMU_OPTS=-no-boot-anim "$here/run_arm.sh" $a $r; else EMU_OPTS= "$here/run_arm.sh" $a $r; fi
  done
done
