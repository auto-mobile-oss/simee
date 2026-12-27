---
kind: changed
---
x86-64 translator: a block that is there for one process's address is copied for another's, and not translated again.
Programs start 10 to 16% faster: `getprop` through adb takes 113 ms and not 130 (API 36, 4 vCPUs, AMD EPYC 9V74) (#4837).
