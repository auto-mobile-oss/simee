---
kind: fixed
---
adb no longer stays `offline` after a guest reboot on QEMU's x86 board: emu forgot the adb client that was waiting for the guest's adbd when the guest rebooted, and now offers it to the next boot.
