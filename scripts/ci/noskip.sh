#!/usr/bin/env bash
# Measurement only: runs one test and fails it when it says that it skipped its work, so nextest's summary lists it.
out=$(mktemp)
"$@" >"$out" 2>&1
rc=$?
cat "$out"
if [[ $rc == 0 ]] && grep -qE '^(SKIP|SKIPPED|skipped|skipping)([ :]|$)|: skipped( |$|,)' "$out"; then rc=77; fi
rm -f "$out"
exit "$rc"
