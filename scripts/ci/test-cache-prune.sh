#!/usr/bin/env bash
# Tests for scripts/ci/cache-prune.sh against a saved `actions/caches` answer:
#
#   bash scripts/ci/test-cache-prune.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-cache-prune.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
entry() { # id, key, created_at, ref
  printf '{"id":%s,"key":"%s","created_at":"%s","ref":"%s","size_in_bytes":1000000000}' "$1" "$2" "$3" "${4:-refs/heads/main}"
}
{
  printf '{"total_count":8,"actions_caches":['
  entry 1 v0-rust-desktop-Darwin-arm64-aa8383e4-da2095e8 2026-12-04T05:36:00Z
  printf ,
  entry 2 v0-rust-desktop-Darwin-arm64-aa8383e4-e4b42034 2026-12-05T08:32:04Z
  printf ,
  entry 3 v0-rust-macos-release-Darwin-arm64-aa8383e4-cf29dc24 2026-12-05T01:07:49Z
  printf ,
  entry 4 v0-rust-macos-release-Darwin-arm64-aa8383e4-e6d2f8a5 2026-12-05T08:32:24Z
  printf ,
  entry 5 v0-rust-macos-Darwin-arm64-11111111-e6d2f8a5 2026-12-01T00:00:00Z
  printf ,
  entry 6 v0-rust-macos-Darwin-arm64-aa8383e4-e6d2f8a5 2026-12-05T08:14:23Z
  printf ,
  entry 7 v0-rust-linux-Linux-x64-14b8acc6-e6d2f8a5 2026-12-01T00:00:00Z refs/pull/9/merge
  printf ,
  entry 8 v0-rust-linux-Linux-x64-14b8acc6-00000000 2026-12-02T00:00:00Z
  printf ,
  entry 9 rustup-1.99.1-aarch64-apple-darwin-ca46dc2f 2026-12-01T00:00:00Z
  printf ,
  entry 10 rustup-1.99.1-aarch64-apple-darwin-0badf00d 2026-12-02T00:00:00Z
  printf ']}'
} >"$work/caches.json"
out=$(bash "$here/cache-prune.sh" "$work/caches.json" 2>&1)
rc=$?
pass() { echo "ok   $1"; }
fail() {
  echo "FAIL $1: $out"
  fails=$((fails + 1))
}
has() { # description, text that must be in the output
  if [[ $out == *"$2"* ]]; then pass "$1"; else fail "$1"; fi
}
lacks() { # description, text that must not be in the output
  if [[ $out != *"$2"* ]]; then pass "$1"; else fail "$1"; fi
}
if [ "$rc" = 0 ]; then pass "exits 0"; else fail "exits 0 (got $rc)"; fi
has "an older lockfile suffix goes" "would delete 1 "
has "an older lockfile suffix goes (macos-release)" "would delete 3 "
has "an older environment hash goes" "would delete 5 "
for id in 2 4 6; do lacks "the newest of each prefix stays ($id)" "delete $id "; done
lacks "another ref's entry is left alone" "delete 7 "
lacks "main's only entry of a prefix stays" "delete 8 "
lacks "non-rust-cache entries are left alone" "delete 9 "
lacks "non-rust-cache entries are left alone" "delete 10 "
has "reports the total" "3.00 GB"
echo '{"actions_caches":[]}' >"$work/empty.json"
out=$(bash "$here/cache-prune.sh" "$work/empty.json" 2>&1)
rc=$?
if [ "$rc" = 0 ] && [[ $out == "no superseded"* ]]; then pass "nothing to prune is quiet"; else fail "nothing to prune is quiet"; fi
exit $((fails > 0))
