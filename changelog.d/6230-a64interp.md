---
kind: added
---
`simee-emu-a64cpu` and `simee-emu-a64interp` are an interpreter for an arm64 guest at EL0 and EL1:
integer instructions, loads and stores with exclusives and atomics, branches, system registers,
exceptions and address translation (#6230). Floating point and Advanced SIMD are not in it yet, and
nothing in `emu` runs on it.
