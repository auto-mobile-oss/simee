---
kind: added
---
`simee-emu-a64cpu` and `simee-emu-a64interp` are an interpreter for an arm64 guest at EL0 and EL1:
integer instructions, loads and stores with exclusives and atomics, branches, system registers,
exceptions, address translation, and floating point and Advanced SIMD with FP16, AES, SHA, dot
product, I8MM and BF16 (#6230). Nothing in `emu` runs on it yet.
