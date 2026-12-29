#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/cache-usage.sh against saved `actions/caches` answers:
#
#   bash scripts/ci/test-cache-usage.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-cache-usage.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
pass() { echo "ok   $1"; }
fail() {
  echo "FAIL $1 (exit $rc): $out"
  fails=$((fails + 1))
}
check() { # description, expected exit, expected text, bytes of the main entry
  printf '{"actions_caches":[{"id":1,"key":"v0-rust-linux-Linux-x64-a-b","ref":"refs/heads/main","last_accessed_at":"2026-12-09T10:00:00Z","size_in_bytes":%s},{"id":2,"key":"v0-rust-linux-Linux-x64-c-d","ref":"refs/pull/7/merge","last_accessed_at":"2026-12-09T09:00:00Z","size_in_bytes":500000000}]}' "$4" >"$work/c.json"
  out=$(bash "$here/cache-usage.sh" "$work/c.json" 2>&1)
  rc=$?
  if [ "$rc" = "$2" ] && [[ $out == *"$3"* ]]; then pass "$1"; else fail "$1"; fi
}
check "under the warning level is quiet" 0 "7.50 GB in 2 entries" 7000000000
check "past 8 GB warns and passes" 0 "::warning::" 7600000000
check "past 9.5 GB still only warns" 0 "::warning::" 9450000000
check "past 10 GB still only warns" 0 "::warning::" 12000000000
check "bytes per ref" 0 "500 MB	1 entries	refs/pull/7/merge" 1000000000
check "the largest entry first" 0 "Largest entries:
1000 MB	refs/heads/main	v0-rust-linux-Linux-x64-a-b	last used 2026-12-09T10:00:00Z
500 MB" 1000000000
check "main's bytes per family, a pull request's entry left out" 0 "Main's entries by family:
1000 MB	1 entries	v0-rust-linux-Linux-x64	last used 2026-12-09T10:00:00Z" 1000000000
# Two system image entries and two rust-cache entries on main, one Chrome on a pull request: the warning names
# the largest families and the ones holding two entries, not the pull request's Chrome.
cat >"$work/w.json" <<'JSON'
{"actions_caches":[
 {"id":1,"key":"windows-sysimg-android-35-default-x86_64-v1","ref":"refs/heads/main","last_accessed_at":"2026-12-01T00:00:00Z","size_in_bytes":3300000000},
 {"id":2,"key":"windows-sysimg-android-36-default-x86_64-v1","ref":"refs/heads/main","last_accessed_at":"2026-12-02T00:00:00Z","size_in_bytes":3300000000},
 {"id":3,"key":"v0-rust-desktop-Linux-x64-aa-bb","ref":"refs/heads/main","last_accessed_at":"2026-12-03T00:00:00Z","size_in_bytes":1500000000},
 {"id":4,"key":"golden-android-36-default-x86_64-a-b-v1","ref":"refs/heads/main","last_accessed_at":"2026-12-03T00:00:00Z","size_in_bytes":600000000},
 {"id":5,"key":"chrome-Linux-X64-141.0.7390.54","ref":"refs/pull/7/merge","last_accessed_at":"2026-12-03T00:00:00Z","size_in_bytes":500000000}]}
JSON
out=$(bash "$here/cache-usage.sh" "$work/w.json" 2>&1)
rc=$?
w="Largest families on main: windows-sysimg-default-x86_64 (6600 MB), v0-rust-desktop-Linux-x64 (1500 MB), other (600 MB). Holding more than one entry (cache-prune.sh keeps one): windows-sysimg-default-x86_64"
if [ "$rc" = 0 ] && [[ $out == *"::warning::"*"$w"* ]]; then pass "the warning names the largest families and the doubled one"; else fail "the warning names the largest families and the doubled one"; fi
if [[ $out == *"6600 MB	2 entries	windows-sysimg-default-x86_64	last used 2026-12-02T00:00:00Z"* ]] && [[ $out != *"entries	chrome-Linux-X64"* ]]; then pass "families total main's entries only"; else fail "families total main's entries only"; fi
if [[ $out != *"::warning::"*"golden"* ]]; then pass "a big entry alone is not named as a warning"; else fail "a big entry alone is not named as a warning"; fi
echo '{"actions_caches":[]}' >"$work/empty.json"
out=$(bash "$here/cache-usage.sh" "$work/empty.json" 2>&1)
rc=$?
if [ "$rc" = 0 ] && [[ $out == *"0.00 GB in 0 entries"* ]]; then pass "an empty cache passes"; else fail "an empty cache passes"; fi
echo '{}' >"$work/bad.json"
out=$(bash "$here/cache-usage.sh" "$work/bad.json" 2>&1)
rc=$?
if [ "$rc" = 2 ]; then pass "an answer with no entry list fails"; else fail "an answer with no entry list fails"; fi
# Every page is read: a fake `gh` answers 100 entries on page 1 and one on page 2.
mkdir "$work/bin"
cat >"$work/bin/gh" <<'GH'
#!/usr/bin/env bash
case "$*" in
  *page=1) jq -n '{actions_caches: [range(100) | {id: ., key: "k\(.)", ref: "refs/heads/main", size_in_bytes: 10000000}]}' ;;
  *page=2) echo '{"actions_caches":[{"id":100,"key":"last","ref":"refs/heads/main","size_in_bytes":1000000000}]}' ;;
  *) echo "unexpected: $*" >&2; exit 1 ;;
esac
GH
chmod +x "$work/bin/gh"
out=$(PATH="$work/bin:$PATH" GITHUB_REPOSITORY=o/r bash "$here/cache-usage.sh" 2>&1)
rc=$?
if [ "$rc" = 0 ] && [[ $out == *"2.00 GB in 101 entries"* ]]; then pass "reads every page"; else fail "reads every page"; fi
exit $((fails > 0))
