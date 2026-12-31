---
kind: added
---
`EMU_ARM_CPU=interpreter` runs the arm64 board on simee's own CPU, on hosts without a hypervisor.
Its graphics memory is mapped by the CPU itself, so `surfaceflinger` starts, and it keeps
translations and decoded instructions between instructions (#6233).
