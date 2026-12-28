---
kind: added
---
The x86-64 translator's interpreter runs a kernel's instructions too: control and debug registers, MSRs, segment loads, far
transfers, system calls and `iret`, and exceptions and interrupts through the IDT of every mode, with single steps and
hardware breakpoints. `turn` fetches, decodes, runs and delivers. Task switches aren't built: one stops the machine and says
so (#4833).
