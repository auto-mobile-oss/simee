---
kind: added
---
The x86-64 translator's CPU model offers a guest RDRAND and RDSEED on a host that has them, with the host's own numbers, so an
Android guest's first programs don't wait for the kernel to gather randomness (#4834).
