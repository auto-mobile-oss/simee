#!/usr/bin/env bash
# kvm-unit-tests on simee's own x86 board and on QEMU, both under KVM (#4822).
#
#   scripts/ci/kvm-unit-tests.sh <kvm-unit-tests, built> <x86_boot> <output dir> < programs
#
# Each line of input is a number of CPUs, a program and its arguments. Neither machine has QEMU's test
# device, so what needs it is skipped or fails on both. Prints a line a program: its PASS, FAIL and SKIP
# counts and its exit code on each ("none": it didn't end within 45 s). Fails when simee's board fails a
# test that QEMU passes, runs fewer of them, or doesn't end where QEMU does.
set -euo pipefail
tests=${1:?kvm-unit-tests} boot=${2:?x86_boot} out=${3:?output dir}
here=$(cd "$(dirname "$0")" && pwd)
mkdir -p "$out"
ram=512 bad=0
# An NMI that lands on the instruction after `sti`: KVM's alone, on either machine's in-kernel APIC. On AMD
# it failed under QEMU in 3 of 7 runs and here in all 7.
known='nmi-after-sti'
results() { tr -d '\r' <"$2" | sed -n "s/^$1: //p" | sort -u; } # results <PASS or FAIL> <log>
# worse <native log> <QEMU's>: what simee's board does worse, if anything.
worse() {
  comm -23 <(results FAIL "$1") <(results FAIL "$2") | { grep -vE "$known" || true; } | sed 's/^/fails /'
  [ "$(grep -acE '^(PASS|FAIL)' "$1")" -ge "$(grep -acE '^(PASS|FAIL)' "$2")" ] || echo "ran fewer tests"
  if grep -aq '^--- DONE:' "$2" && ! grep -aq '^--- DONE:' "$1"; then echo "didn't end"; fi
}
summary() { # summary <log>
  local code
  code=$(tr -d '\r' <"$1" | sed -n 's/^--- DONE: \([0-9]*\) ---.*/\1/p' | head -1)
  echo "$(grep -ac '^PASS' "$1" || true) $(grep -ac '^FAIL' "$1" || true) $(grep -ac '^SKIP' "$1" || true) ${code:-none}"
}
on_qemu() { # on_qemu <cpus> <program> <args> <log>: QEMU can't end by itself without its test device.
  local pid
  qemu-system-x86_64 -nodefaults -no-user-config -machine pc,accel=kvm,kernel_irqchip=split -cpu host -smp "$1" -m "$ram" \
    -display none -serial "file:$4" -kernel "$tests/x86/$2.flat" -append "$3" -initrd "$out/env" </dev/null >"$4.err" 2>&1 &
  pid=$!
  for _ in $(seq 225); do
    if grep -aq '^--- DONE:' "$4" 2>/dev/null || ! kill -0 "$pid" 2>/dev/null; then break; fi
    sleep 0.2
  done
  kill "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  touch "$4"
}
printf '%-32s %-28s %s\n' "program" "native: pass fail skip exit" "qemu: pass fail skip exit" | tee "$out/summary.txt"
while read -r cpus program args; do
  [ -n "$cpus" ] || continue
  name=$program${args:+-${args// /-}}-$cpus
  while [ -e "$out/$name.native" ]; do name+=+; done # The same line again: another go.
  printf 'NR_CPUS=%s\nMEMSIZE=%s\nTEST_DEVICE=0\nBOOTLOADER=1\n' "$cpus" "$ram" >"$out/env"
  # shellcheck disable=SC2086 # The program's arguments are words.
  python3 -I "$here/kvm-unit-test-image.py" "$tests/x86/$program.flat" "$out/env" "$out/$name.img" "$ram" $args
  "$boot" "$out/$name.img" --mem "$ram" --cpus "$cpus" --timeout 45 --expect "--- DONE: " --expect " ---" >"$out/$name.native" 2>"$out/$name.native.err" </dev/null || true
  on_qemu "$cpus" "$program" "$args" "$out/$name.qemu"
  printf '%-32s %-28s %s\n' "$name" "$(summary "$out/$name.native")" "$(summary "$out/$name.qemu")" | tee -a "$out/summary.txt"
  rm "$out/$name.img"
  while read -r what; do
    echo "::error::$name: simee's board, unlike QEMU: $what"
    bad=1
  done < <(worse "$out/$name.native" "$out/$name.qemu")
done
exit "$bad"
