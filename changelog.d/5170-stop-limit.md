---
kind: fixed
---
Android: `emu` no longer waits forever for a machine that doesn't go down (#5170). When taking it down is stuck in one step for 10 s (a vCPU thread or a device that doesn't end) after the console's `kill`, `-quit-after-boot`, or the guest's own power-off, reset or fault, `emu` says which step it was and exits with status 1. A disk's last writes, and `emu`'s own output once the machine is down, still take as long as they need. Only a signal had a limit before.
