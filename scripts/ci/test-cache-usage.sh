#!/usr/bin/env bash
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
  printf '{"actions_caches":[{"id":1,"key":"v0-rust-linux-Linux-x64-a-b","ref":"refs/heads/main","size_in_bytes":%s},{"id":2,"key":"qemu-9-x86_64-Linux-v1","ref":"refs/pull/7/merge","size_in_bytes":500000000}]}' "$4" >"$work/c.json"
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
1000 MB	refs/heads/main	v0-rust-linux-Linux-x64-a-b
500 MB" 1000000000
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
