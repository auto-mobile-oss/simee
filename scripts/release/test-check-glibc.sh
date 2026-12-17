#!/usr/bin/env bash
# Tests check-glibc.sh against a fake objdump, so it runs on any host.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cat >"$tmp/objdump" <<'FAKE'
#!/bin/sh
cat "$FAKE_SYMS"
FAKE
chmod +x "$tmp/objdump"
export PATH="$tmp:$PATH"

run() { FAKE_SYMS="$tmp/syms" "$here/check-glibc.sh" "$@" >/dev/null 2>&1; }

printf '0 DF *UND* 0 (GLIBC_2.17) memcpy\n0 DF *UND* 0 (GLIBC_2.35) a\n' >"$tmp/syms"
run x || {
  echo "FAIL: 2.35 passes at the default floor"
  exit 1
}
printf '0 DF *UND* 0 (GLIBC_2.9) a\n0 DF *UND* 0 (GLIBC_2.43) sin\n' >"$tmp/syms"
run x && {
  echo "FAIL: 2.43 must fail"
  exit 1
}
printf '0 DF *UND* 0 (GLIBC_2.9) a\n0 DF *UND* 0 (GLIBC_2.100) b\n' >"$tmp/syms"
run x && {
  echo "FAIL: 2.100 sorts above 2.35"
  exit 1
}
printf '0 DF *UND* 0 (GLIBC_2.39) a\n' >"$tmp/syms"
run --max 2.39 x || {
  echo "FAIL: --max 2.39 passes 2.39"
  exit 1
}
echo ok
