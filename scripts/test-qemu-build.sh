#!/usr/bin/env bash
# Tests for scripts/qemu-build.sh that need no QEMU build: its pin agrees with the other places
# that pin the same release, a tarball that doesn't match the pin is refused and deleted, a missing
# build dependency is named, and every patch is a unified diff with a description.
#
#   scripts/test-qemu-build.sh
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
root=$(dirname "$here")
work=$(mktemp -d "${TMPDIR:-/tmp}/test-qemu-build.XXXXXX")
trap 'rm -rf "$work"' EXIT
fails=0
check() {
  if [ "$2" = ok ]; then echo "ok   $1"; else
    echo "FAIL $1"
    fails=$((fails + 1))
  fi
}
is() { if "$@"; then echo ok; else echo no; fi; }

pin() { sed -n "s/^$2=//p" "$1" | head -1; }
wf() { sed -n "s/^  $1: *//p" "$root/.github/workflows/${2:-software-mode.yml}" | head -1; }
version=$(pin "$here/qemu-build.sh" VERSION)
sha=$(pin "$here/qemu-build.sh" SHA256)

# 1. One release is pinned in several places; they must move together.
check "the workflow pins the same version" "$(is test "$(wf QEMU_VERSION)" = "$version")"
# The cache key is qemu-<version>-...; cache-prune.sh keeps only the newest per arch and OS, so
# workflows that disagree would delete each other's entry on main.
for w in bench-linux.yml bench-linux-matrix.yml; do
  check "$w pins the same version" "$(is test "$(wf QEMU_VERSION "$w")" = "$version")"
done
check "the workflow pins the same SHA-256" "$(is test "$(wf QEMU_SHA256)" = "$sha")"
check "soft-host.sh pins the same version" "$(is test "$(pin "$here/bench/soft-host.sh" QEMU_VERSION)" = "$version")"
check "soft-host.sh pins the same SHA-256" "$(is test "$(pin "$here/bench/soft-host.sh" QEMU_SHA256)" = "$sha")"

check "qemu-pin.txt pins the same QEMU version" "$(is test "$(sed -n 's/^qemu=//p' "$root/crates/emu-sdk/qemu-pin.txt" | head -1)" = "$version")"

# 2. Stub tools so the dependency check passes on any host; a download then reaches the pin check.
mkdir -p "$work/bin" "$work/web" "$work/cache"
for t in cc make ninja python3 pkg-config patch tar xz; do
  printf '#!/bin/sh\nexit 0\n' >"$work/bin/$t"
  chmod +x "$work/bin/$t"
done
echo "not a tarball" >"$work/web/qemu-$version.tar.xz"
out=$(PATH="$work/bin:$PATH" QEMU_BASE_URL="file://$work/web" "$here/qemu-build.sh" --dest "$work/cache" 2>&1)
rc=$?
check "a tarball off the pin fails" "$(is test "$rc" -ne 0)"
check "...and the error names the pin" "$(is grep -q "does not match the pinned SHA-256 $sha" <<<"$out")"
check "...and the bad file is not kept" "$(is test ! -e "$work/cache/qemu-$version.tar.xz")"

# 3. A missing tool is named before anything downloads: a PATH of the stubs and the plain utilities
# the script uses, with no ninja.
mkdir -p "$work/nobin"
for t in cc make python3 pkg-config patch tar xz; do cp "$work/bin/$t" "$work/nobin/$t"; done
for t in bash sed cat cut head tr mkdir mktemp rm mv basename dirname nproc curl sha256sum; do
  ln -s "$(command -v "$t")" "$work/nobin/$t" 2>/dev/null
done
out=$(PATH="$work/nobin" QEMU_BASE_URL="file://$work/nowhere" "$(command -v bash)" "$here/qemu-build.sh" --dest "$work/cache" 2>&1)
check "a missing ninja is named" "$(is grep -q 'missing: ninja' <<<"$out")"

# 3b. qemu-deps.sh names every missing dependency and prints the apt line for exactly those (#4388).
out=$(PATH="$work/nobin" "$(command -v bash)" "$here/qemu-deps.sh" --for bench 2>&1)
rc=$?
check "qemu-deps.sh: missing dependencies are exit 1" "$(is test "$rc" -eq 1)"
check "...it names the missing tool and library" "$(is grep -q 'missing: .*ninja.*flex.*bison' <<<"$out")"
out=$(PATH="$work/nobin" "$(command -v bash)" "$here/qemu-deps.sh" --for bench --apt 2>&1)
check "...--apt prints one apt-get line with ninja-build, flex and bison" "$(is grep -Eq '^apt-get install -y .*ninja-build.*flex.*bison' <<<"$out")"
check "...and doesn't list what is present" "$(is test -z "$(grep -E 'build-essential|xz-utils' <<<"$out")")"
out=$(PATH="$work/nobin" "$(command -v bash)" "$here/qemu-deps.sh" --apt 2>&1)
check "qemu-deps.sh --for build (qemu-build.sh's path) needs ninja but not flex or bison" "$(grep -Eq '^apt-get install -y .*ninja-build' <<<"$out" && ! grep -Eq 'flex|bison|libfdt' <<<"$out" && echo ok)"
"$here/qemu-deps.sh" --bogus >/dev/null 2>&1
check "qemu-deps.sh: an unknown argument is exit 2" "$(is test $? -eq 2)"

# 4. Arguments.
out=$("$here/qemu-build.sh" --only no-such-patch --dest "$work/cache" 2>&1)
check "--only with no match fails" "$(is grep -q 'matches no patch' <<<"$out")"
out=$("$here/qemu-build.sh" --also no-such-patch --dest "$work/cache" 2>&1)
check "--also with no match fails" "$(is grep -q 'matches no patch' <<<"$out")"
out=$("$here/qemu-build.sh" --bogus 2>&1)
check "an unknown argument fails" "$(is grep -q 'unknown argument' <<<"$out")"

# 5. Every patch: numbered, described before its first diff, a unified diff against a/ and b/.
for p in "$here"/qemu/patches/*.patch "$here"/qemu/optional/*.patch; do
  n=$(basename "$p")
  check "$n is numbered" "$(is grep -Eq '^[0-9]{4}-' <<<"$n")"
  check "$n has a description" "$(is test "$(head -1 "$p" | wc -c)" -gt 20)"
  check "$n has a diff" "$(is grep -q '^+++ b/' "$p")"
done

[ "$fails" -eq 0 ] || {
  echo "$fails failed"
  exit 1
}
