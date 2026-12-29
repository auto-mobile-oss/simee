#!/usr/bin/env bash
# stop.sh <label>: stops the emu that boot_once.sh started (by its recorded pid) and waits for it.
. "$(dirname "$0")/env.sh"
pid=$(cat "$RES/$1.pid") || exit 1
kill -INT $pid 2>/dev/null
for _ in $(seq 60); do kill -0 $pid 2>/dev/null || exit 0; sleep 1; done
kill -KILL $pid
