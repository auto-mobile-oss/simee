#!/usr/bin/env bash
# Runs before every job on a Fly runner: stamp the job, empty /work/tmp, and keep the volume under 80% by removing
# the least recently used checkout's `target`.
set -uo pipefail
date +%s >/work/last-job
# The last job's temporary files (one job at a time runs here).
find /work/tmp -mindepth 1 -maxdepth 1 -exec rm -rf {} + 2>/dev/null
# Private, as a per-user TMPDIR should be: tests refuse a directory under one others can write
# (netsim's log directory, `secure_dir`).
chmod 0700 /work/tmp
used() { df --output=pcent /work | tail -1 | tr -dc 0-9; }
while [ "$(used)" -ge 80 ]; do
  oldest=$(find /work/_work -mindepth 3 -maxdepth 3 -type d -name target -printf '%T@ %p\n' 2>/dev/null | sort -n | head -1 | cut -d' ' -f2-)
  [ -n "$oldest" ] || break
  echo "fly-runner: volume at $(used)%, removing $oldest"
  rm -rf "$oldest"
done
