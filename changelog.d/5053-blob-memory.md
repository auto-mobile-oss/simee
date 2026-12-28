---
kind: fixed
---
`emu` on its own x86 board could end on its own with `KVM_RUN failed: Bad address`: the renderer freed a graphics buffer that the guest still had mapped. Each buffer now lives until the guest's mapping of it is gone (#5053).
