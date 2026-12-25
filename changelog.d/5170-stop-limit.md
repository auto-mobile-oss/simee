---
kind: fixed
---
Android: every way to stop `emu` has a limit (#5170): when taking the machine down is stuck in one step for 10 s (a vCPU thread or a device that doesn't end) after the console's `kill`, `-quit-after-boot`, or the guest's own power-off, reset or fault, `emu` says which step it was and exits with status 1. A disk's last writes still take as long as they need. Only a signal had a limit before.
