---
kind: added
---
The x86-64 translator runs SSE to SSE4.2, MMX and x87 instructions, and SHA and AES on a host that has them: the host's CPU
does the arithmetic, so rounding, NaNs and exception flags are its own, and an instruction between registers costs what it
does natively. A guest's x87 registers are loaded only when a block uses them. `x86-diff` compares all of them with a real CPU too, and its tests compare
generated code (#4839).
