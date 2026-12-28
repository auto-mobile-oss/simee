#!/usr/bin/env bash
# Do QEMU's cached translations survive a page table change they shouldn't? Runs tcg-bare.c, a small
# kernel of its own, under each QEMU given (software mode, no Android, about a second each):
#
#   scripts/qemu/bare-test.sh "$(scripts/qemu-build.sh)" [another-qemu-system-x86_64 ...]
#
# Exits 1 when any of them gives a wrong answer. Needs an x86_64 gcc and objcopy.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
[ $# -gt 0 ] || {
  echo "usage: ${0##*/} QEMU..." >&2
  exit 2
}
dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT

"${CC:-gcc}" -m64 -O2 -Wall -Wextra -ffreestanding -fno-pic -fno-pie -no-pie -fno-stack-protector \
  -fcf-protection=none -fno-asynchronous-unwind-tables -fno-builtin -mno-red-zone -mno-sse -mno-mmx \
  -nostdlib -static -Wl,-Ttext-segment=0x100000,-z,max-page-size=4096,-z,noexecstack,--build-id=none \
  -o "$dir/bare64" "$here/tcg-bare.c"
# The loader takes 32-bit files only; the code inside starts in 32-bit mode.
"${OBJCOPY:-objcopy}" -O elf32-i386 "$dir/bare64" "$dir/bare"

failed=0
for qemu in "$@"; do
  status=0
  timeout 60 "$qemu" -nodefaults -no-user-config -display none -M pc -accel tcg -cpu max -m 64M \
    -kernel "$dir/bare" -serial stdio -device isa-debug-exit,iobase=0xf4,iosize=1 >"$dir/out" 2>&1 </dev/null || status=$?
  echo "== $qemu"
  cat "$dir/out"
  if [ "$status" = 33 ]; then
    echo "pass"
  else
    echo "FAIL (status $status)"
    failed=1
  fi
done
exit "$failed"
