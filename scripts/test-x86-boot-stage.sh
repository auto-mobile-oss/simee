#!/usr/bin/env bash
# scripts/x86-boot-stage.sh on fixture logs: the probe boot's lines reach stage 6, a log with
# Android's init lines reaches stage 10 and one with nothing reaches none; an unreadable log fails.
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
expect() { # <log> <furthest-line fragment>
  out="$(bash "$here/x86-boot-stage.sh" "$1")"
  grep -q -- "furthest stage: $2" <<<"$out" || {
    echo "test-x86-boot-stage: want '$2', got: $out" >&2
    exit 1
  }
}
cat >"$tmp/probe.log" <<'L'
[    0.000000] Linux version 6.6.66-android15-8
[    0.000000] ACPI: RSDP 0x00000000000E0000 000024 (v02 SIMEE )
00:00: ttyS0 at I/O 0x3f8 (irq = 4, base_baud = 115200) is a 16550A
[    0.799453] Run /init as init process
simee-x86-boot-ok
L
expect "$tmp/probe.log" "6/11 probe /init wrote"
{
  cat "$tmp/probe.log"
  echo "ACPI: PCI Root Bridge [PCI0] (domain 0000 [bus 00-ff])"
  echo "virtio_blk virtio0: [vda] 4194304 512-byte logical blocks"
} >"$tmp/disk.log"
expect "$tmp/disk.log" "7/11 virtio-pci disk"
{
  cat "$tmp/disk.log"
  echo "EXT4-fs (vda1): mounted filesystem"
  echo "init: init first stage started!"
  echo "init: init second stage started!"
} >"$tmp/android.log"
expect "$tmp/android.log" "10/11 Android second-stage"
echo "[ 12.0] init: Command 'setprop sys.boot_completed 1'" >>"$tmp/android.log"
expect "$tmp/android.log" "11/11 sys.boot_completed"
: >"$tmp/empty.log"
expect "$tmp/empty.log" "none"
if bash "$here/x86-boot-stage.sh" "$tmp/missing.log" 2>/dev/null; then
  echo "test-x86-boot-stage: a missing log should fail" >&2
  exit 1
fi
echo "test-x86-boot-stage: ok"
