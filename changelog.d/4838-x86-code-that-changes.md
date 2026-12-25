---
kind: added
---
simee's own x86-64 CPU keeps up with guest code that changes while it runs: stores from any vCPU, through another address or from a
device, and pages that are remapped. A store beside code no longer leaves its block for the interpreter. `emu` doesn't use it yet
(#4838).
