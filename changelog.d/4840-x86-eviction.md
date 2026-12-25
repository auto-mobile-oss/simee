---
kind: changed
---
x86-64 translator: each vCPU stores new blocks in a 64 KiB piece of the code cache of its own, and a full cache makes room without stopping
the vCPUs (#4838, #4840). `emu` doesn't use it yet.
