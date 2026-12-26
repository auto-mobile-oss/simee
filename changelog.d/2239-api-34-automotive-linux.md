---
kind: added
---
`emu` boots the API 34 Automotive image with Google APIs on x86-64 Linux (#2239). It refused it before,
because the image draws with the host's GL and there is none on Linux. It now draws through its own
ANGLE, and videos play. The Play Store Automotive image and API 34 phone and Wear OS images are still
refused, and the message says what doesn't work on them yet.
In QEMU (`EMU_X86_BOARD=qemu`), `emu` now refuses Automotive images before API 36, which never finished
booting there: that board has no sound card. simee's own CPU runs them without KVM.
