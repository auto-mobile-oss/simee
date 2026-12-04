#!/usr/bin/env bash
# Tests for scripts/ci/cache-usage.sh against saved API answers:
#
#   bash scripts/ci/test-cache-usage.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-cache-usage.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() { # description, expected exit, expected text, bytes
  printf '{"full_name":"a/b","active_caches_size_in_bytes":%s,"active_caches_count":22}' "$4" >"$work/u.json"
  out=$(bash "$here/cache-usage.sh" "$work/u.json" 2>&1)
  rc=$?
  if [ "$rc" = "$2" ] && [[ $out == *"$3"* ]]; then
    echo "ok   $1"
  else
    echo "FAIL $1 (exit $rc): $out"
    fails=$((fails + 1))
  fi
}
check "under the warning level is quiet" 0 "7.50 GB" 7500000000
check "past 8 GB warns and passes" 0 "::warning::" 8100000000
check "past 9.5 GB fails" 1 "::error::" 9950000000
echo '{}' >"$work/bad.json"
if bash "$here/cache-usage.sh" "$work/bad.json" >/dev/null 2>&1; then
  echo "FAIL an answer with no usage passes"
  fails=$((fails + 1))
else
  echo "ok   an answer with no usage fails"
fi
exit $((fails > 0))
