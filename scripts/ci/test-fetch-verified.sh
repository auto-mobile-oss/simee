#!/usr/bin/env bash
# scripts/ci/fetch-verified.sh on local files: the right bytes are kept, others stop it and leave
# nothing (#5776).
#
#   bash scripts/ci/test-fetch-verified.sh
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
dir=$(mktemp -d "${TMPDIR:-/tmp}/test-fetch-verified.XXXXXX")
trap 'rm -rf "$dir"' EXIT
export FETCH_RETRIES=0
failed=0
check() {
  if [[ $2 == ok ]]; then echo "ok   $1"; else
    echo "FAIL $1"
    failed=1
  fi
}

printf 'tool\n' >"$dir/tool"
if command -v sha256sum >/dev/null 2>&1; then sha=$(sha256sum <"$dir/tool"); else sha=$(shasum -a 256 <"$dir/tool"); fi
sha=${sha%% *}

"$here/fetch-verified.sh" "file://$dir/tool" "$sha" "$dir/kept" >/dev/null 2>&1 || true
check "the expected bytes are kept" "$(cmp -s "$dir/tool" "$dir/kept" && echo ok)"

rc=0
out=$("$here/fetch-verified.sh" "file://$dir/tool" "0000${sha:4}" "$dir/refused" 2>&1) || rc=$?
check "other bytes stop it" "$([[ $rc -eq 1 ]] && echo ok)"
check "it names the download" "$(grep -q "file://$dir/tool has SHA-256 $sha" <<<"$out" && echo ok)"
check "nothing is left" "$([[ ! -e $dir/refused && ! -e $dir/refused.part ]] && echo ok)"

rc=0
out=$("$here/fetch-verified.sh" "file://$dir/missing" "$sha" "$dir/none" 2>&1) || rc=$?
check "a failed download stops it" "$([[ $rc -eq 1 && ! -e $dir/none ]] && echo ok)"

exit "$failed"
