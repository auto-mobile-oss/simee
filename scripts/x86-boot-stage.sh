#!/usr/bin/env bash
# Reports how far an x86 boot got from its serial console log (windows-x86-boot.yml's summary):
# every stage below as reached or not, and the furthest one. Reporting only: the exit status is 0
# unless the log can't be read, so a stage that regresses shows in the summary and the job's own
# `--expect` lines keep deciding pass or fail. Stages are in boot order; a later stage's marker is
# what Linux or Android's init prints once that stage is done.
#
#   scripts/x86-boot-stage.sh <console log>
set -euo pipefail
log="${1:?usage: x86-boot-stage.sh <console log>}"
[[ -r "$log" ]] || {
  echo "x86-boot-stage: cannot read $log" >&2
  exit 2
}
# name|extended regex
stages=(
  "kernel decompressed and running|Linux version "
  "ACPI tables read|ACPI: RSDP "
  "PCI root bridge from the DSDT|PCI Root Bridge \\[PCI0\\]"
  "ttyS0 registered|ttyS0 at I/O 0x3f8"
  "userspace (pid 1)|Run /init as init process"
  "probe /init wrote to /dev/console|simee-x86-boot-ok"
  "virtio-pci disk probed|virtio_blk virtio[0-9]+: .*\\[vd[a-z]\\]"
  "system image mounted|EXT4-fs \\(vd[a-z][0-9]*\\): mounted|erofs \\(device vd[a-z][0-9]*\\): mounted"
  "Android first-stage init|init: init first stage started"
  "Android second-stage init|init: init second stage started"
  "sys.boot_completed|sys\\.boot_completed"
)
furthest=0
total=${#stages[@]}
for i in "${!stages[@]}"; do
  name="${stages[$i]%%|*}"
  re="${stages[$i]#*|}"
  if grep -Eq -- "$re" "$log"; then
    mark="reached"
    furthest=$((i + 1))
  else
    mark="not reached"
  fi
  printf '%2d. %-36s %s\n' "$((i + 1))" "$name" "$mark"
done
if ((furthest == 0)); then
  echo "furthest stage: none (no kernel banner)"
else
  name="${stages[$((furthest - 1))]%%|*}"
  echo "furthest stage: $furthest/$total $name"
fi
