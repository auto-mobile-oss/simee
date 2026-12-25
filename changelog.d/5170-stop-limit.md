---
kind: fixed
---
Android: every way to stop `emu` has a limit (#5170): when a vCPU thread hasn't ended 10 s after the console's `kill`, `-quit-after-boot`, or the guest's own power-off, reset or fault, `emu` says which thread it waited for and exits with status 1. Only a signal had a limit before.
