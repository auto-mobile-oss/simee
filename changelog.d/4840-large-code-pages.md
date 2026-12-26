---
kind: changed
---
simee's own x86-64 CPU (#4840) keeps translated code in large host pages where Linux makes them, which takes 1 to 3 s off a boot of API 36
measured on an EPYC 7763. It needs no setting of the host and no more memory.
