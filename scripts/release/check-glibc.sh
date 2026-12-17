#!/usr/bin/env bash
# Fails when an ELF binary needs a GLIBC symbol version newer than a floor (default 2.35, what
# the Linux release is built against: Ubuntu 22.04). Usage: check-glibc.sh [--max X.Y] <elf>...
# A release built on a newer image silently needs a newer libc than users have (#4258).
set -euo pipefail

max=2.35
if [ "${1:-}" = --max ]; then
  max=$2
  shift 2
fi
[ $# -gt 0 ] || {
  echo "usage: check-glibc.sh [--max X.Y] <elf>..." >&2
  exit 2
}

status=0
for bin in "$@"; do
  # objdump -T lists `GLIBC_2.43` among the version tags of dynamic symbols.
  newest=$(objdump -T "$bin" | grep -o 'GLIBC_[0-9][0-9.]*' | sed 's/^GLIBC_//' | sort -uV | tail -n1 || true)
  if [ -z "$newest" ]; then
    echo "$bin: no GLIBC symbol versions (static or not an ELF binary)"
    continue
  fi
  if [ "$(printf '%s\n%s\n' "$newest" "$max" | sort -V | tail -n1)" != "$max" ]; then
    echo "::error::$bin needs GLIBC_$newest, newer than the floor GLIBC_$max: build the Linux release on an older runner image" >&2
    status=1
  else
    echo "$bin: newest GLIBC_$newest (floor $max)"
  fi
done
exit $status
