---
kind: changed
---
x86-64 translator: a block that is there for one process's address is copied for another's, and not translated again.
Programs start faster by a sixth: `getprop` takes 146 ms and not 173, and an empty program 63 ms and not 77 (API 36, 4 vCPUs, AMD EPYC 7763).
`EMU_X86_CHECK` no longer takes what the renderer writes to mapped memory for a mistake of a block (#4837, #4834).
