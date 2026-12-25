#!/usr/bin/env bash
# needs: jq
# Tests for scripts/ci/cache-prune.sh against a saved `actions/caches` answer:
#
#   bash scripts/ci/test-cache-prune.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/test-cache-prune.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
entry() { # id, key, created_at, ref, last_accessed_at
  printf '{"id":%s,"key":"%s","created_at":"%s","last_accessed_at":"%s","ref":"%s","size_in_bytes":1000000000}' \
    "$1" "$2" "$3" "${5:-$3}" "${4:-refs/heads/main}"
}
{
  printf '{"total_count":29,"actions_caches":['
  # Older, but a pull request still on the old lockfile restored it after main saved entry 2.
  entry 1 v0-rust-desktop-Darwin-arm64-aa8383e4-da2095e8 2026-12-04T05:36:00Z refs/heads/main 2026-12-05T09:00:00Z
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
  entry 10 rustup-1.100.0-aarch64-apple-darwin-0badf00d 2026-12-02T00:00:00Z
  printf ,
  entry 11 rustup-1.99.1-x86_64-apple-darwin-ca46dc2f 2026-12-01T00:00:00Z
  printf ,
  entry 12 chrome-macOS-ARM64-140.0.7339.80 2026-12-01T00:00:00Z
  printf ,
  entry 13 chrome-macOS-ARM64-141.0.7390.54 2026-12-03T00:00:00Z
  printf ,
  entry 14 chrome-Linux-X64-140.0.7339.80 2026-12-01T00:00:00Z
  printf ,
  entry 15 qemu-9.2.0-x86_64-Linux-v1 2026-12-01T00:00:00Z
  printf ,
  entry 16 golden-android-36-default-x86_64-abc-def-v1 2026-12-01T00:00:00Z
  printf ,
  entry 17 ondevice-gradle-aaaa1111 2026-12-01T00:00:00Z
  printf ,
  entry 18 ondevice-gradle-bbbb2222 2026-12-05T00:00:00Z
  printf ,
  entry 19 ondevice-gradle-bbbb2222 2026-12-06T00:00:00Z
  printf ,
  entry 20 windows-sysimg-android-36-google_apis-x86_64-v1 2026-12-01T00:00:00Z
  printf ,
  entry 21 windows-sysimg-android-36-google_apis-x86_64-v2 2026-12-05T00:00:00Z
  printf ,
  entry 22 windows-sysimg-android-36-google_apis_playstore-x86_64-v1 2026-12-01T00:00:00Z
  printf ,
  entry 23 qemu-11.1.3-x86_64-Linux-v1 2026-12-05T00:00:00Z
  printf ,
  entry 24 qemu-11.1.3-aarch64-Linux-v1 2026-12-01T00:00:00Z
  printf ,
  entry 25 ondevice-gradle-cccc3333 2026-12-07T00:00:00Z refs/pull/9/merge
  printf ,
  entry 26 toolchain-Linux-X64-1111111111111111111111111111111111111111111111111111111111111111 2026-12-01T00:00:00Z
  printf ,
  entry 27 toolchain-Linux-X64-2222222222222222222222222222222222222222222222222222222222222222 2026-12-05T00:00:00Z
  printf ,
  entry 28 deps-Linux-X64-linux-ca46dc2f37b98696-d7134170aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-8323988014bc41d2 2026-12-01T00:00:00Z
  printf ,
  entry 29 deps-Linux-X64-linux-ca46dc2f37b98696-e8245281bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-9a34c0d1e2f3a4b5 2026-12-05T00:00:00Z
  printf ,
  entry 30 ondevice-gradle-build-1111111111111111111111111111111111111111 2026-12-01T00:00:00Z
  printf ,
  entry 31 ondevice-gradle-build-2222222222222222222222222222222222222222 2026-12-05T00:00:00Z
  printf ,
  entry 32 verify-lean-Linux-1111111111111111111111111111111111111111111111111111111111111111 2026-12-01T00:00:00Z
  printf ,
  entry 33 verify-lean-Linux-2222222222222222222222222222222222222222222222222222222222222222 2026-12-05T00:00:00Z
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
has "the Lean proofs' older pins go" "would delete 32 "
lacks "the Lean proofs' newest entry stays" "delete 33 "
lacks "another ref's entry is left alone" "delete 7 "
lacks "main's only entry of a prefix stays" "delete 8 "
has "an older toolchain goes" "would delete 9 "
has "an older Chrome goes" "would delete 12 "
for id in 10 11 13 14; do lacks "the newest toolchain or Chrome per platform stays ($id)" "delete $id "; done
has "an older QEMU version goes" "would delete 15 "
for id in 23 24; do lacks "the newest QEMU per arch and OS stays ($id)" "delete $id "; done
lacks "golden images are left alone" "delete 16 "
has "an older Gradle key goes" "would delete 17 "
has "the older of two Gradle entries under one key goes" "would delete 18 "
lacks "the newest Gradle entry stays" "delete 19 "
lacks "a pull request's Gradle entry is left alone" "delete 25 "
has "an older system image version goes" "would delete 20 "
for id in 21 22; do lacks "the newest system image per tag and ABI stays ($id)" "delete $id "; done
has "an older ci-setup toolchain goes" "would delete 26 "
has "an older ci-setup dependency entry goes" "would delete 28 "
has "an older Gradle build cache goes" "would delete 30 "
lacks "the newest Gradle build cache stays" "delete 31 "
lacks "the build cache is its own family: the dependency cache's newest stays" "delete 19 "
for id in 27 29; do lacks "the newest ci-setup entry per family stays ($id)" "delete $id "; done
has "reports the total" "13.00 GB"
echo '{"actions_caches":[]}' >"$work/empty.json"
out=$(bash "$here/cache-prune.sh" "$work/empty.json" 2>&1)
rc=$?
if [ "$rc" = 0 ] && [[ $out == "no superseded"* ]]; then pass "nothing to prune is quiet"; else fail "nothing to prune is quiet"; fi
# Deleting for real, through a fake `gh`: id 1 deletes, id 3 is already gone (another prune got it
# first), id 5 fails.
mkdir "$work/bin"
cat >"$work/bin/gh" <<EOF
#!/usr/bin/env bash
case "\$*" in
  *page=1) cat "$work/caches.json" ;;
  *caches/1) ;;
  *caches/3) echo "gh: Not Found (HTTP 404)" >&2; exit 1 ;;
  *) echo "gh: Server Error (HTTP 500)" >&2; exit 1 ;;
esac
EOF
chmod +x "$work/bin/gh"
out=$(PATH="$work/bin:$PATH" GITHUB_REPOSITORY=o/r bash "$here/cache-prune.sh" 2>&1)
rc=$?
has "a delete is reported" "deleted 1 "
has "an entry already deleted is not a failure" "already gone 3 "
has "a failed delete warns" "::warning::could not delete cache 5 "
has "a failed delete says why" "HTTP 500"
has "only what was deleted counts" "1.00 GB"
if [ "$rc" = 1 ]; then pass "a failed delete fails the run"; else fail "a failed delete fails the run (got $rc)"; fi
exit $((fails > 0))
