#!/usr/bin/env bash
# Runs before every job on a Fly runner: stamp the job, and keep the volume under 80% by removing
# the least recently used checkout's `target`.
set -uo pipefail
date +%s >/work/last-job
used() { df --output=pcent /work | tail -1 | tr -dc 0-9; }
while [ "$(used)" -ge 80 ]; do
  oldest=$(find /work/_work -mindepth 3 -maxdepth 3 -type d -name target -printf '%T@ %p\n' 2>/dev/null | sort -n | head -1 | cut -d' ' -f2-)
  [ -n "$oldest" ] || break
  echo "fly-runner: volume at $(used)%, removing $oldest"
  rm -rf "$oldest"
done
