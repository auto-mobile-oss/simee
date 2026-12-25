---
kind: added
---
`x86-diff` compares system and segment instructions too, each through a whole turn: control and debug registers, MSRs,
descriptor tables, far transfers, system calls, interrupts and their frames, single steps and breakpoints. What a CPU or KVM
does otherwise has a rule that names the instruction and the state (#4834).
