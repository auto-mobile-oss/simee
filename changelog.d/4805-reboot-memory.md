---
kind: fixed
---
emu on Linux gives the memory its renderer freed back to the host at every guest reboot: over 20 reboots of an x86 guest, emu's own memory stays under 460 MiB, where it grew to 1.4 GiB (#4805).
