#!/bin/bash
# Builds through the machine's build scheduler: a small request (one core, under 1 GB). Fails if it did not run.
cd "$(dirname "$0")" || exit 1
. ./env.sh
waaagh build run --kind build --tool generic --cores-min 1 --cores-max 2 --mem-peak-mb 900 --wait 60m -- timeout 150 bash build.sh >"$O/build.log" 2>&1
rc=$?
grep -v deprecated "$O/build.log" | grep -v 'waaagh build: waiting'
[ $rc = 0 ] || echo "BUILD FAILED rc=$rc"
exit $rc
