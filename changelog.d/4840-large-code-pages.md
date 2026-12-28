---
kind: changed
---
simee's own x86-64 CPU (#4840) keeps translated code in large host pages where Linux makes them, so Android
boots faster. It needs no setting of the host and no more memory.
